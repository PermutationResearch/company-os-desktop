//! ACP harness: spawns an Agent Client Protocol agent (JSON-RPC 2.0 over
//! stdio, protocol v1) and maps its session updates onto [`AgentEvent`]s.
//!
//! KEPT ONLY for agents built ground-up on ACP: Grok ([`AcpHarness::grok`],
//! `grok agent stdio`), Devin ([`AcpHarness::devin`], `devin acp`), Hermes
//! ([`AcpHarness::hermes`], `hermes acp`) and Antigravity
//! ([`AcpHarness::antigravity`], Google's `agy_acp_server`, installed from its
//! pinned release archive), plus the Company OS governed lanes — pi
//! ([`AcpHarness::pi`], `pi-acp`), omp ([`AcpHarness::omp`], `omp acp`) and
//! cursor ([`AcpHarness::cursor`], `cursor-agent acp`). Pi, Claude, Codex and
//! Cursor also have native drivers ([`crate::ClaudeHarness`],
//! [`crate::CodexHarness`], [`crate::CursorHarness`]) after adapter-mediated
//! ACP kept manufacturing done-status bugs the native wires don't have
//! (turn-hold bookkeeping vs the CLI's own eager result).
//!
//! - `initialize` (protocolVersion 1, fs/terminal capabilities declined) →
//!   `session/new`, or `session/load` with a fresh-session fallback when
//!   resuming; replayed history during a load is dropped (the doc already
//!   holds it).
//! - `session/prompt` owns the turn: its response's `stopReason` ends the
//!   turn (`cancelled` → Interrupted, `refusal` → Errored, else Completed).
//! - `session/update` notifications normalize per [`normalize::map_update`].
//! - Permission requests auto-accept with the agent's preferred allow option
//!   (zeron sessions run unattended); question-shaped requests block on the
//!   engine's input bridge.
//! - Steering: agents advertising `_session/steering` get mid-turn injection;
//!   others queue steers and deliver them as the next `session/prompt` at the
//!   turn boundary. The session stays parked between turns while the
//!   steering mailbox lives.
//! - Turn stop ([`crate::TurnControl::stop_turn`]): `session/cancel` settles
//!   the prompt `cancelled`; the agent and its session take the next prompt.
//! - Interrupt: `session/cancel`, escalating SIGTERM → SIGKILL; the stream
//!   always ends with `Done { status: Interrupted }`.

mod antigravity_paths;
mod cursor;
mod desktop_control;
mod devin_models;
mod normalize;
mod subagent;
mod subagent_devin;
mod system_message;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::process::{ChildStdin, ChildStdout};
use async_trait::async_trait;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

use company_os_viewport::{events_from_acp_update, sanitize_agent_events};
#[cfg(test)]
use zeron_proto::TodoItem;
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ModelOption, ModelOptionChoice, ModelReadiness,
    ProviderErrorClass, ReasoningLevel, RunRequest, SlashCommand, SteeringMode, ToolCall,
    UserInputAnswer, UserInputQuestion,
};

use crate::company_auth::{
    CompanyOsBinding, CompanyOsRuntimeGrant, HostModelBinding, NativeActionApproval,
    NativeActionDecision, NativeActionIntent, NativeActionStatus, VerifiedCompanyAuthorization,
};
use crate::jsonrpc::{Incoming, RpcClient};
pub(crate) use crate::process::owned as child;
use crate::process::{Command, Stdio};
use crate::scratch::ScratchDir;
use crate::{
    CancellationToken, Harness, HarnessError, HarnessExecutionLane, RunControls, Signal,
    send_signal, shutdown_child,
};
use child::Child;
use normalize::{cursor_todo_events, map_update, parse_commands, preferred_allow_option};
use subagent::SubagentTracker;
use subagent_devin::DevinTracker;

const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
// The one-file server unpacks on launch. A local cold probe took 1.903s, but
// slower disks need substantially more headroom than the generic 10s budget.
const ANTIGRAVITY_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(90);
/// Per-agent configuration: which binary to spawn and what to tell the picker.
struct AcpAgentSpec {
    id: HarnessId,
    display_name: &'static str,
    /// Binary name searched on PATH (and platform install dirs).
    executable: &'static str,
    /// Env var overriding executable resolution (tests, custom installs).
    env_override: &'static str,
    /// Arguments that put the binary in ACP-serving mode.
    args: &'static [&'static str],
    /// Pinned npm package (`name@version`) installed ONCE into the managed
    /// adapters dir when the binary isn't already present — the launch then
    /// spawns `node <entry>` directly, keeping npm (and every way a user's
    /// npm state can break) out of chat turns. See [`crate::adapter_install`].
    npm_package: Option<&'static str>,
    /// pinned release archive for this platform, installed once into the
    /// managed adapters dir when the binary isn't already present. See
    /// [`crate::archive_install`].
    archive: Option<crate::archive_install::ArchivePin>,
    /// Extra install locations to probe after PATH.
    extra_paths: fn() -> Vec<PathBuf>,
    /// The agent's own CLI binary (`claude`, `codex`, …) — what "installed"
    /// means to the user. Distinct from `executable` where the spawned adapter
    /// wraps the CLI (third-party ACP adapters), and the npx
    /// fallback deliberately doesn't count: npx can fetch an adapter on
    /// demand, but an absent CLI still means no logins/config to drive.
    cli_executable: &'static str,
    /// Extra install locations probed for [`Self::cli_executable`].
    cli_extra_paths: fn() -> Vec<PathBuf>,
    /// Search summary + install hint for the NotInstalled error.
    install_hint: &'static str,
    models: fn() -> Vec<Model>,
    steering_mode: SteeringMode,
    /// Effort ladder surfaced in the picker; applied per session via the
    /// `thought_level` config option (must mirror the registry descriptor).
    reasoning_levels: &'static [ReasoningLevel],
    /// Transform applied to the initial prompt and every steer — Claude's
    /// Ultrathink is a prompt-prefix convention, not an effort flag.
    prompt_transform: fn(Option<ReasoningLevel>, &str) -> String,
    /// Preference-ordered `thought_level` value ids for the run's reasoning
    /// (per-agent clamping, e.g. Claude xhigh→max off the xhigh family). The
    /// first value the agent actually advertises wins.
    effort_values: fn(Option<ReasoningLevel>, Option<&str>) -> Vec<&'static str>,
    /// Levels appended to a DISCOVERED model's non-empty ladder: modes the
    /// wire can't advertise because they aren't `thought_level` values.
    ladder_extras: &'static [ReasoningLevel],
    /// The agent emits `_x.ai/session/prompt_complete` (Grok): treat it as
    /// the AUTHORITATIVE turn end — grok's `session/prompt` RPC can hang
    /// silently after the turn really finished (field reports: total silent
    /// non-response on some machines). The prompt response stays as the
    /// fallback; whichever lands first settles the turn, exactly once.
    prompt_complete_extension: bool,
    /// Bound on prompt-send → FIRST sign of life on the wire. `None`
    /// disables. Grok's healthy runs acknowledge a prompt within
    /// milliseconds (queue bookkeeping precedes any model work), so total
    /// silence past this window is a wedged agent (a stale shared leader,
    /// a dead update check) — surface a visible error chip instead of
    /// indefinite Working.
    prompt_stall: Option<Duration>,
    /// Agent-specific advice appended to the stall error chip: what a wedge
    /// usually means for THIS agent and what the user can check.
    stall_hint: &'static str,
    /// the agent advertises every effort as its own model id (`…-low`,
    /// `…-high`) instead of a `thought_level` option: discovered variants fold
    /// into one row with a ladder, and a run sends the variant for its level.
    effort_in_model_id: bool,
    /// auth method to sign in with when `session/new` answers auth_required —
    /// for agents that expect the client to pick one before the first session.
    auth_method: Option<&'static str>,
    /// folders of `<skill>/SKILL.md` the agent loads itself but never
    /// advertises, listed as slash commands alongside its own.
    skill_dirs: fn() -> Vec<PathBuf>,
    /// advertised commands the picker leaves out.
    hidden_commands: &'static [&'static str],
    /// A prompt cancelled before it produced anything vanishes from the
    /// agent's history (Grok, verified live); preemption re-sends its text.
    drops_unstarted_cancelled_prompt: bool,
}

fn identity_transform(_reasoning: Option<ReasoningLevel>, text: &str) -> String {
    text.to_owned()
}

fn prepare_session_prompt(
    harness: HarnessId,
    governed: bool,
    prompt_transform: fn(Option<ReasoningLevel>, &str) -> String,
    reasoning: Option<ReasoningLevel>,
    text: &str,
) -> String {
    let prompt = prompt_transform(reasoning, text);
    if governed && matches!(harness, HarnessId::ClaudeCode | HarnessId::Codex) {
        return format!(
            "Company OS delegation contract: this is a governed provider run. Never use the provider's native subagent or Task action, launch another provider runtime, or imply that a provider-native child is governed. When this run has subagent capability enabled, use the Company OS tool `company_os_delegate_subagent`; it creates a governed Company OS child task/run with its own scope, policy, approvals, memory/context, and receipts. Give delegation an explicit bounded role, directive, workspace scope, and completion condition. If the Company OS delegation tool is unavailable, continue without delegation or ask the operator.\n\n{prompt}"
        );
    }
    if governed
        && matches!(
            harness,
            HarnessId::Omp | HarnessId::CompanyOs | HarnessId::OpenRouter
        )
    {
        return format!(
            "Company OS tool-name bridge for Oh My Pi: `company_os_health` -> `mcp__company_os_health`. Use the authorized MCP tool directly when listed. In Python eval use exactly two lines, e.g. for company_os_health:\nresult = await company_os.health({{}})\nprint(result)\nUse only an admitted tool and its JSON object arguments. Preserve all approvals.\n\n{prompt}"
        );
    }
    prompt
}

fn company_os_acp_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(root) = std::env::var_os("HSMII_HOME").map(PathBuf::from) {
        paths.push(root.join("scripts").join("company-os-acp"));
    }
    if let Some(root) = PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().nth(4) {
        paths.push(root.join("scripts").join("company-os-acp"));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        paths.push(
            home.join("hyper-stigmergic-morphogenesisII")
                .join("scripts")
                .join("company-os-acp"),
        );
    }
    paths
}

fn company_os_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::CompanyOs,
        display_name: "Company OS",
        executable: "company-os-acp",
        env_override: "COMPANY_OS_ACP_EXECUTABLE",
        args: &[],
        npm_package: None,
        archive: None,
        extra_paths: company_os_acp_paths,
        cli_executable: "company-os-acp",
        cli_extra_paths: company_os_acp_paths,
        install_hint: "Company OS provider broker (set COMPANY_OS_PROVIDER_BROKER_EXECUTABLE or HSMII_HOME)",
        models: || {
            vec![Model {
                // The default Company OS picker is the governed provider
                // route, not a second direct ACP runtime. Keep the policy
                // label visible while making the model that reaches the
                // admission/receipt/MCP path explicit and truthful.
                id: "openrouter/openrouter/free".into(),
                label: "Company OS policy".into(),
                description: Some(
                    "OpenRouter's zero-cost model router through the governed OMP compatibility adapter with Company OS-scoped MCP tools and receipts".into(),
                ),
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            }, crate::governed_catalog::cache_evidenced_openrouter_model()]
        },
        steering_mode: SteeringMode::TurnBoundary,
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The Company OS broker is likely not running.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

/// PATH + login-shell + extra dirs + node-version-manager scan for a binary.
pub(crate) fn find_on_paths(exe: &str, extra: Vec<PathBuf>) -> Option<PathBuf> {
    crate::executable::find_on_paths(exe, extra)
}

/// Generic effort ladder for agents without their own clamping rules.
fn default_effort_values(
    reasoning: Option<ReasoningLevel>,
    _model: Option<&str>,
) -> Vec<&'static str> {
    let Some(level) = reasoning else {
        return Vec::new();
    };
    match level {
        ReasoningLevel::Minimal => vec!["minimal", "low"],
        ReasoningLevel::Low => vec!["low", "minimal"],
        ReasoningLevel::Medium => vec!["medium"],
        ReasoningLevel::High => vec!["high"],
        ReasoningLevel::XHigh => vec!["xhigh", "x-high", "high"],
        ReasoningLevel::Max => vec!["max", "xhigh", "high"],
        ReasoningLevel::Ultra | ReasoningLevel::Ultracode | ReasoningLevel::Ultrathink => {
            vec!["ultra", "max", "high"]
        }
    }
}

fn claude_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::ClaudeCode,
        display_name: "Claude Code",
        executable: "claude-agent-acp",
        env_override: "CLAUDE_ACP_EXECUTABLE",
        args: &[],
        npm_package: Some("@agentclientprotocol/claude-agent-acp@0.66.0"),
        archive: None,
        extra_paths: npm_global_paths("claude-agent-acp"),
        cli_executable: "claude",
        cli_extra_paths: || {
            let mut dirs = npm_global_bins("claude");
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                // The native installer's launcher location.
                dirs.push(home.join(".claude").join("local").join("claude"));
            }
            dirs
        },
        install_hint: "claude-agent-acp (searched PATH, the login shell's PATH, npm \
             global bins, and fnm/nvm/volta/pnpm/bun install dirs; falls back to \
             `npx -y @agentclientprotocol/claude-agent-acp` when npx is available; \
             install with `npm install -g @agentclientprotocol/claude-agent-acp`; \
             set CLAUDE_ACP_EXECUTABLE to override)",
        models: crate::claude::catalog::static_models,
        // `_session/steering` advertised by the adapter: priority-`now`
        // injection, pre-empting the current generation.
        steering_mode: SteeringMode::StepBoundary,
        reasoning_levels: &[
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
            ReasoningLevel::Max,
        ],
        prompt_transform: crate::claude::catalog::apply_ultrathink,
        effort_values: |reasoning, model| {
            crate::claude::catalog::to_effort(reasoning, model)
                .into_iter()
                .collect()
        },
        // Ultrathink is a prompt-prefix mode (see `prompt_transform`), so it
        // never appears among the adapter's `thought_level` values.
        ladder_extras: &[ReasoningLevel::Ultrathink],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn codex_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Codex,
        display_name: "Codex",
        executable: "codex-acp",
        env_override: "CODEX_ACP_EXECUTABLE",
        args: &[],
        npm_package: Some("@agentclientprotocol/codex-acp@1.1.14"),
        archive: None,
        extra_paths: npm_global_paths("codex-acp"),
        cli_executable: "codex",
        cli_extra_paths: || npm_global_bins("codex"),
        install_hint: "codex-acp (searched PATH, the login shell's PATH, npm global \
             bins, and fnm/nvm/volta/pnpm/bun install dirs; falls back to \
             `npx -y @agentclientprotocol/codex-acp` when npx is available; install \
             with `npm install -g @agentclientprotocol/codex-acp`; set \
             CODEX_ACP_EXECUTABLE to override)",
        models: crate::codex::catalog::static_models,
        steering_mode: SteeringMode::StepBoundary,
        reasoning_levels: crate::codex::catalog::REASONING_LEVELS,
        prompt_transform: identity_transform,
        effort_values: |reasoning, _model| {
            crate::codex::catalog::to_effort(reasoning)
                .into_iter()
                .collect()
        },
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

/// npm-global bin dirs for an adapter binary (`npm i -g` installs).
fn npm_global_paths(exe: &'static str) -> fn() -> Vec<PathBuf> {
    // fn pointers can't capture; probe the fixed npm-global locations and
    // append the exe at call time via a small per-exe shim table.
    match exe {
        "claude-agent-acp" => || npm_global_bins("claude-agent-acp"),
        "codex-acp" => || npm_global_bins("codex-acp"),
        "pi-acp" => || npm_global_bins("pi-acp"),
        _ => || Vec::new(),
    }
}

fn npm_global_bins(exe: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local").join("bin").join(exe));
        dirs.push(home.join(".npm-global").join("bin").join(exe));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin").join(exe));
    dirs.push(PathBuf::from("/usr/local/bin").join(exe));
    dirs
}

/// Devin's `thought_level` also offers `none` ("No Thinking"), which the
/// catalog maps to Zeron's lowest level.
fn devin_effort_values(
    reasoning: Option<ReasoningLevel>,
    model: Option<&str>,
) -> Vec<&'static str> {
    match reasoning {
        Some(ReasoningLevel::Minimal) => vec!["none", "minimal", "low"],
        _ => default_effort_values(reasoning, model),
    }
}

fn grok_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::executable::home_dir() {
        dirs.push(home.join(".local").join("bin").join("grok"));
        dirs.push(home.join(".grok").join("bin").join("grok"));
        dirs.push(home.join(".npm-global").join("bin").join("grok"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin/grok"));
    dirs.push(PathBuf::from("/usr/local/bin/grok"));
    dirs
}

fn grok_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Grok,
        display_name: "Grok",
        executable: "grok",
        env_override: "GROK_EXECUTABLE",
        // Flag placement verified against grok 1.0.4: `--no-auto-update` is
        // TOP-LEVEL (before the subcommand) and kills the launch-time update
        // check (a silent multi-second network stall); `--no-leader` lives on
        // the `agent` subcommand and starts a fresh agent even when
        // `[cli] use_leader` is set — leader mode ATTACHES `agent stdio` to a
        // shared process via ~/.grok/leader.sock, so a wedged/stale leader
        // (the user's TUI) reads as total silent non-response in zeron.
        args: &["--no-auto-update", "agent", "--no-leader", "stdio"],
        npm_package: Some("@xai-official/grok@1.0.4"),
        archive: None,
        extra_paths: grok_install_paths,
        cli_executable: "grok",
        cli_extra_paths: grok_install_paths,
        install_hint: "grok (searched PATH, the login shell's PATH, ~/.local/bin, \
             ~/.grok/bin, ~/.npm-global/bin, /opt/homebrew/bin, /usr/local/bin, and \
             fnm/nvm/volta/pnpm/bun install dirs; install with \
             `curl -fsSL https://x.ai/cli/install.sh | bash` or \
             `npm install -g @xai-official/grok`; set GROK_EXECUTABLE to override)",
        models: || {
            vec![Model {
                id: "grok-4.5".into(),
                label: "Grok 4.5".into(),
                description: Some("xAI's coding model — 500k context".into()),
                reasoning_levels: vec![
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                    ReasoningLevel::High,
                ],
                options: Vec::new(),
                readiness: Default::default(),
            }]
        },
        // No `_session/steering` extension: a steer preempts the generation
        // (waiting out running tools) and continues the turn — immediate.
        steering_mode: SteeringMode::StepBoundary,
        // Grok Build's advertised efforts (default high); applied through the
        // session's `thought_level` config option.
        reasoning_levels: &[
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
        ],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        // Verified live (1.0.4): the notification fires with the echoed
        // `_meta.promptId`, just ahead of the RPC response.
        prompt_complete_extension: true,
        prompt_stall: Some(Duration::from_secs(30)),
        stall_hint: "The agent process is likely wedged — a stale shared leader \
             process or a hung startup check; zeron launches it with --no-leader \
             and --no-auto-update to avoid both.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: true,
    }
}

fn cursor_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local").join("bin").join("cursor-agent"));
        dirs.push(home.join(".cursor").join("bin").join("cursor-agent"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin/cursor-agent"));
    dirs.push(PathBuf::from("/usr/local/bin/cursor-agent"));
    dirs
}

fn cursor_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Cursor,
        display_name: "Cursor",
        executable: "cursor-agent",
        env_override: "CURSOR_EXECUTABLE",
        // Native ACP server — no adapter package in between.
        args: &["acp"],
        npm_package: None,
        archive: None,
        extra_paths: cursor_install_paths,
        cli_executable: "cursor-agent",
        cli_extra_paths: cursor_install_paths,
        install_hint: "cursor-agent (searched PATH, the login shell's PATH, ~/.local/bin, \
             ~/.cursor/bin, /opt/homebrew/bin, and /usr/local/bin; install with \
             `curl https://cursor.com/install -fsS | bash`, then `cursor-agent login`; \
             set CURSOR_EXECUTABLE to override)",
        // Fallback only: `session/new` advertises the account's models and
        // the wire always wins. Keep this list to well-known public ids.
        models: || {
            vec![
                Model {
                    id: "auto-smart".into(),
                    label: "Auto".into(),
                    description: Some("Cursor picks the model per request".into()),
                    reasoning_levels: Vec::new(),
                    options: vec![cursor::optimize_for_option(Some("balanced"))],
                    readiness: Default::default(),
                },
                Model {
                    id: "composer-2.5".into(),
                    label: "Composer 2.5".into(),
                    description: Some("Cursor's own fast coding model".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
            ]
        },
        // No `_session/steering` extension: steers deliver at turn boundaries.
        steering_mode: SteeringMode::TurnBoundary,
        // Descriptor ladder stays empty; live discovery fills it for families
        // that actually advertise effort variants (see `cursor::enrich_models`).
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        // Cursor has no thought_level config option — effort rides the model
        // id. When a collapsed family exposes a Reasoning ladder, these
        // tokens pick the matching sibling via `cursor::pick_model_id`.
        effort_values: |reasoning, _| reasoning.map(cursor::effort_tokens).unwrap_or_default(),
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn devin_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::executable::home_dir() {
        // The official installer's launcher symlink (the binary lives below
        // ~/.local/share/devin/cli/_versions).
        dirs.push(home.join(".local").join("bin").join("devin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin/devin"));
    dirs.push(PathBuf::from("/usr/local/bin/devin"));
    dirs
}

fn devin_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Devin,
        display_name: "Devin",
        executable: "devin",
        env_override: "DEVIN_EXECUTABLE",
        args: &["acp"],
        // Native ACP server — no adapter package in between.
        npm_package: None,
        archive: None,
        extra_paths: devin_install_paths,
        cli_executable: "devin",
        cli_extra_paths: devin_install_paths,
        install_hint: "devin (searched PATH, the login shell's PATH, ~/.local/bin, \
             /opt/homebrew/bin, and /usr/local/bin; install with \
             `curl -fsSL https://cli.devin.ai/install.sh | bash` or \
             `brew install --cask devin-cli`, then `devin auth login`; set \
             DEVIN_EXECUTABLE to override)",
        // Fallback metadata only: discovery uses `devin models list`, grouped
        // into one model per family with effort levels (see `devin_models`).
        models: || {
            vec![
                Model {
                    id: "swe-1-7-medium".into(),
                    label: "SWE-1.7 Medium".into(),
                    description: Some("Devin's default coding model".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
                Model {
                    id: "claude-fable-5-1-high".into(),
                    label: "Claude Fable 5.1 High".into(),
                    description: Some("Anthropic's frontier model through Devin".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
                Model {
                    id: "adaptive".into(),
                    label: "Adaptive".into(),
                    description: Some("Devin picks the model per request".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
            ]
        },
        // No `_session/steering` extension: a steer preempts the generation
        // (waiting out running tools) and continues the turn — immediate.
        steering_mode: SteeringMode::StepBoundary,
        // Effort levels are per model (catalog groups, see `devin_models`)
        // and applied through the session's `thought_level` option.
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values: devin_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn hermes_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = crate::executable::home_dir() {
        dirs.push(home.join(".local").join("bin").join("hermes"));
        dirs.push(home.join(".hermes").join("bin").join("hermes"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin/hermes"));
    dirs.push(PathBuf::from("/usr/local/bin/hermes"));
    dirs
}

fn hermes_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Hermes,
        display_name: "Hermes",
        executable: "hermes",
        env_override: "HERMES_EXECUTABLE",
        args: &["acp"],
        // Python/uv install — no npm fallback exists.
        npm_package: None,
        archive: None,
        extra_paths: hermes_install_paths,
        cli_executable: "hermes",
        cli_extra_paths: hermes_install_paths,
        install_hint: "hermes (searched PATH, the login shell's PATH, ~/.local/bin, \
             ~/.hermes/bin, /opt/homebrew/bin, /usr/local/bin, and fnm/nvm/volta/pnpm/bun \
             install dirs; install with \
             `curl -fsSL https://hermes-agent.nousresearch.com/install.sh | bash`, then \
             `cd ~/.hermes/hermes-agent && uv pip install -e '.[acp]'` for the ACP \
             server; set HERMES_EXECUTABLE to override)",
        // Hermes derives its model list from the providers the user has
        // authenticated (`hermes model`); these are the Nous flagships every
        // portal account gets. Ids the agent doesn't advertise are skipped by
        // the config-option set, falling back to the agent's own default.
        models: || {
            vec![
                Model {
                    id: "hermes-4-405b".into(),
                    label: "Hermes 4 405B".into(),
                    description: Some("Nous Research's hybrid-reasoning flagship".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
                Model {
                    id: "hermes-4-70b".into(),
                    label: "Hermes 4 70B".into(),
                    description: Some("Faster Hermes 4 — same post-training, 70B".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
            ]
        },
        // No `_session/steering` extension: steers deliver at turn boundaries.
        steering_mode: SteeringMode::TurnBoundary,
        // Hermes exposes no effort config over ACP today (hybrid reasoning is
        // model-internal); revisit when the adapter advertises a ladder.
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn pi_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Pi,
        display_name: "Pi",
        executable: "pi-acp",
        env_override: "PI_ACP_EXECUTABLE",
        args: &[],
        npm_package: Some("pi-acp@0.0.33"),
        archive: None,
        extra_paths: npm_global_paths("pi-acp"),
        cli_executable: "pi",
        cli_extra_paths: || npm_global_bins("pi"),
        install_hint: "pi-acp (searched PATH, the login shell's PATH, npm global bins, \
             and fnm/nvm/volta/pnpm/bun install dirs; falls back to `npx -y pi-acp` \
             when npx is available; install with `npm install -g pi-acp` — requires the \
             pi CLI itself, `npm install -g --ignore-scripts \
             @earendil-works/pi-coding-agent`; set PI_ACP_EXECUTABLE to override)",
        // pi routes models through its own provider config (~/.pi); the picker
        // advertises the pass-through entry and pi keeps whatever the user set
        // up. Unknown ids are skipped by the config-option set.
        models: || {
            vec![Model {
                id: "default".into(),
                label: "pi default".into(),
                description: Some("Runs the model configured in pi (`pi` settings)".into()),
                reasoning_levels: vec![
                    ReasoningLevel::Minimal,
                    ReasoningLevel::Low,
                    ReasoningLevel::Medium,
                    ReasoningLevel::High,
                    ReasoningLevel::XHigh,
                    ReasoningLevel::Max,
                ],
                options: Vec::new(),
                readiness: Default::default(),
            }]
        },
        // The adapter has no `_session/steering` extension: turn boundaries.
        steering_mode: SteeringMode::TurnBoundary,
        // pi's thinking ladder (minimal→max; its extra "off" tier has no zeron
        // equivalent and is left to the agent default).
        reasoning_levels: &[
            ReasoningLevel::Minimal,
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
            ReasoningLevel::Max,
        ],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

/// google's builds as the acp registry lists them (`antigravity-acp`); `None`
/// on platforms without one, where only an explicit override can launch.
fn antigravity_archive() -> Option<crate::archive_install::ArchivePin> {
    let (url, entry, sha512) = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-1.2.1-darwin-arm64.zip",
            "agy_acp_server.par",
            "c0049b1f423ffdf0e6a79a6caa104a27b6368522b1eb2c67d9eeed1424af2a07898a66b475b0824a734a0bdd01264473a7d67d1550357a8607fb136507b0afae",
        )
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        (
            "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-1.2.1-darwin-x86_64.zip",
            "agy_acp_server.par",
            "790541c7e7bbbac1cb15bb4a77b02c53f30c997090487fbf42df16846e2e5d8d4f1cec92038d88956fbec33331ebacefe8faf974aad0690aadc2332215712ff2",
        )
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        (
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-1.2.1-linux-x86_64.zip",
            "agy_acp_server.par",
            "dd9b778479dbfc753661d63ff66a3235e7249e8451af12adc11d26509172de1ff50452c3af57684009bb944314bd587b2be200bab17df743a2706ce4067d6731",
        )
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-1.2.1-linux-arm64.zip",
            "agy_acp_server.par",
            "d907f928609ff2232bfeeec9177fe925d3e02e1773295cfb30097e5c4e134758021bff916ba5ae2e2e2ff81d374564349f268f92a4577bc88370537011473e29",
        )
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        (
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-1.2.1-windows-x86_64.zip",
            "agy_acp_server.exe",
            "515c0af1d00164ca3a608f4ef04caa4ef8045ffa94a3ef2405c9b43c87c7a74c9f71a232c81917353dc3f2d49b69230f935d2ebfa28f7ee021b5aa088f3fa554",
        )
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-1.2.1-windows-arm64.zip",
            "agy_acp_server.exe",
            "ae3f4c2d2255c03d4d9548e10a760a107c41c99e4c6c710bd82758791e4fd497b75bdef0cd2cfd7fdff1a5bb2fee7afd81f5d043da92ab52dce5505dd2aa58b3",
        )
    } else {
        return None;
    };
    Some(crate::archive_install::ArchivePin {
        name: "antigravity-acp",
        version: "1.2.1",
        url,
        entry,
        sha512,
    })
}

fn antigravity_legacy_archive() -> Option<crate::archive_install::ArchivePin> {
    let (url, entry, sha512) = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/macos/agy-acp-server-agy_acp_server_1.1.1-darwin-arm64.zip",
            "agy_acp_server.par",
            "82576ba00164331daeba798db43f9e7c9097b76f0cd536cc07956f976e0132e3500f51b28288f07bdb5a3f90f9702dabc20ca0627edb25aa7e8e50f9fac29b8a",
        )
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        (
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-agy_acp_server_1.1.1-linux-x86_64.zip",
            "agy_acp_server.par",
            "bccda188b2903d3ff7a56691064fc8698f76d7bc2bb0f24e99bb5f8cda02c77f77629edc5dba640d6e713edf8e6576dfa38e88fb532752a53e26710934b5e4f0",
        )
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/linux/agy-acp-server-agy_acp_server_1.1.1-linux-arm64.zip",
            "agy_acp_server.par",
            "f895b4ade624e25f9765c90df66f3a864b19b2d1f2bde2fc485de6b6782ce30be458abed2da587d7cdd2272ea0812a8452639682c6318127e4fe0b4b8fc62dcf",
        )
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        (
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-agy_acp_server_1.1.1-windows-x86_64.zip",
            "agy_acp_server.exe",
            "5f1c7ad17a3f3a877552bcb9c75da7c53d05417916728a3436962d81a136bb136e9d9e35a880c9c8ca4db0fcbab9c76e959b26965c5ce6e16ebdea51e4ea28b5",
        )
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        (
            "https://dl.google.com/agy-extensions/releases/windows/agy-acp-server-agy_acp_server_1.1.1-windows-arm64.zip",
            "agy_acp_server.exe",
            "5ac47faa3d74a447f8c2b0aa6d174360c2fd08d0009368c2eff97ed8f24d0fedc6b798e5709e91d18ab756af9b06657dd9d90103cd37c67392afb94229fcc536",
        )
    } else {
        return None;
    };
    Some(crate::archive_install::ArchivePin {
        name: "antigravity-acp",
        version: "1.1.1",
        url,
        entry,
        sha512,
    })
}

const ANTIGRAVITY_ARCHIVE_NAME: &str = "antigravity-acp";

/// the acp registry's manifest for google's server, the source of releases
/// newer than the pin compiled into this build.
pub const ANTIGRAVITY_REGISTRY_URL: &str = "https://raw.githubusercontent.com/agentclientprotocol/registry/main/antigravity-acp/agent.json";

/// install marker for a release proven by google's code signature, which has
/// no digest in zeron's source to record instead.
const ANTIGRAVITY_SIGNED_MARKER: &str = "google-code-signature";

fn antigravity_entry() -> &'static str {
    if cfg!(windows) {
        "agy_acp_server.exe"
    } else {
        "agy_acp_server.par"
    }
}

fn antigravity_registry_platform() -> Option<&'static str> {
    Some(if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "darwin-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "darwin-x86_64"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-aarch64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        "windows-aarch64"
    } else {
        return None;
    })
}

/// completed installs whose marker proves their origin: a digest pinned by
/// this or an earlier build, or google's verified code signature.
fn trusted_antigravity_installs() -> Vec<(semver::Version, PathBuf)> {
    let pins: Vec<_> = [antigravity_archive(), antigravity_legacy_archive()]
        .into_iter()
        .flatten()
        .collect();
    crate::archive_install::installed_versions(ANTIGRAVITY_ARCHIVE_NAME)
        .into_iter()
        .filter_map(|(version, marker)| {
            let parsed = semver::Version::parse(&version).ok()?;
            let trusted = pins
                .iter()
                .any(|pin| pin.version == version && pin.sha512 == marker)
                || (crate::code_signature::SUPPORTED && marker == ANTIGRAVITY_SIGNED_MARKER);
            if !trusted {
                return None;
            }
            crate::archive_install::installed_entry_with_marker(
                ANTIGRAVITY_ARCHIVE_NAME,
                &version,
                antigravity_entry(),
                &marker,
            )
            .map(|entry| (parsed, entry))
        })
        .collect()
}

fn newest_antigravity_install() -> Option<(semver::Version, PathBuf)> {
    trusted_antigravity_installs()
        .into_iter()
        .max_by(|(left, _), (right, _)| left.cmp(right))
}

/// whether `executable` is the server zeron installed and may replace.
pub fn is_managed_antigravity_server(executable: &Path) -> bool {
    newest_antigravity_install().is_some_and(|(_, entry)| entry == executable)
}

/// the registry's current release for this platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityRelease {
    pub version: String,
    /// `None` when the manifest has no usable google-hosted archive here.
    archive_url: Option<String>,
}

impl AntigravityRelease {
    /// whether zeron can prove this release's origin before installing it.
    pub fn installable(&self) -> bool {
        antigravity_archive().is_some_and(|pin| pin.version == self.version)
            || (crate::code_signature::SUPPORTED && self.archive_url.is_some())
    }
}

pub fn antigravity_release(manifest: &Value) -> Option<AntigravityRelease> {
    if manifest.get("id")?.as_str()? != ANTIGRAVITY_ARCHIVE_NAME {
        return None;
    }
    let version = manifest.get("version")?.as_str()?;
    semver::Version::parse(version).ok()?;
    let archive_url = antigravity_registry_platform()
        .and_then(|platform| manifest.get("distribution")?.get("binary")?.get(platform))
        .filter(|binary| {
            binary
                .get("cmd")
                .and_then(Value::as_str)
                .is_some_and(|cmd| cmd.strip_prefix("./").unwrap_or(cmd) == antigravity_entry())
        })
        .and_then(|binary| binary.get("archive")?.as_str())
        .filter(|url| is_google_release_url(url))
        .map(str::to_owned);
    Some(AntigravityRelease {
        version: version.to_owned(),
        archive_url,
    })
}

fn is_google_release_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("dl.google.com")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().starts_with("/agy-extensions/releases/")
    })
}

/// install `release` beside earlier ones; launches switch to it once complete.
pub async fn install_antigravity_release(
    release: &AntigravityRelease,
) -> Result<PathBuf, HarnessError> {
    if let Some(pin) = antigravity_archive().filter(|pin| pin.version == release.version) {
        return crate::archive_install::ensure_installed(pin, "Antigravity").await;
    }
    if !crate::code_signature::SUPPORTED {
        return Err(HarnessError::Install(format!(
            "Antigravity {} is not pinned by this build of Zeron; update Zeron to install it",
            release.version
        )));
    }
    let url = release.archive_url.as_deref().ok_or_else(|| {
        HarnessError::Install(format!(
            "the ACP registry lists no Google-hosted Antigravity {} archive for this platform",
            release.version
        ))
    })?;
    let verified = crate::archive_install::VerifiedRelease {
        name: ANTIGRAVITY_ARCHIVE_NAME,
        version: &release.version,
        url,
        entry: antigravity_entry(),
        marker: ANTIGRAVITY_SIGNED_MARKER,
    };
    let expected = release.version.clone();
    crate::archive_install::install_verified(&verified, "Antigravity", |dir| async move {
        crate::code_signature::verify_google_signed(&dir).await?;
        // a signature proves google built the server, not that it is the
        // release the registry named; the install directory, and so launch
        // order, is keyed by that name.
        confirm_reported_version(&dir.join(antigravity_entry()), &expected).await
    })
    .await
}

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(60);

async fn confirm_reported_version(server: &Path, expected: &str) -> Result<(), HarnessError> {
    let mut command = Command::new(server);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(VERSION_PROBE_TIMEOUT, command.output())
        .await
        .map_err(|_| {
            HarnessError::Install(format!(
                "the downloaded Antigravity server did not report its version within {}s",
                VERSION_PROBE_TIMEOUT.as_secs()
            ))
        })??;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    match antigravity_build_version(&text) {
        Some(reported) if reported == expected => Ok(()),
        Some(reported) => Err(HarnessError::Install(format!(
            "the ACP registry lists Antigravity {expected}, but its archive contains {reported}"
        ))),
        None => Err(HarnessError::Install(format!(
            "the downloaded Antigravity {expected} server reported no build label"
        ))),
    }
}

/// the release in `--version` output's `Build label:` line. google's build
/// metadata also names branch revisions, which are not releases.
pub fn antigravity_build_version(output: &str) -> Option<String> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix("Build label: "))
        // 1.1.1 prefixed its label with the target name; 1.2.1 dropped it.
        .map(|label| label.trim_start_matches("agy_acp_server_"))
        .filter(|version| semver::Version::parse(version).is_ok())
        .map(str::to_owned)
}

/// remove trusted installs older than the one launches resolve to. a version
/// still running (in any process, including another zeron) is kept, and on
/// failure to inspect processes nothing is removed.
pub fn prune_superseded_antigravity_installs() {
    let Some((newest, _)) = newest_antigravity_install() else {
        return;
    };
    let Some(adapters) = crate::adapter_install::adapters_root() else {
        return;
    };
    let Some(running) = running_command_lines() else {
        return;
    };
    for (version, entry) in trusted_antigravity_installs() {
        let Some(dir) = entry.parent().filter(|_| version < newest) else {
            continue;
        };
        let prefixes = install_path_prefixes(dir);
        if running.iter().any(|line| {
            let line = comparable_path(line);
            prefixes.iter().any(|prefix| line.contains(prefix))
        }) {
            continue;
        }
        // windows also refuses to rename a directory holding a running
        // image, which covers processes the scan could not open.
        let trash = adapters.join(format!(
            ".trash-{ANTIGRAVITY_ARCHIVE_NAME}-{version}-{}",
            std::process::id()
        ));
        if std::fs::rename(dir, &trash).is_ok()
            && let Err(error) = std::fs::remove_dir_all(&trash)
        {
            tracing::warn!(%error, %version, "could not remove a superseded Antigravity server");
        }
    }
}

#[cfg(unix)]
fn running_command_lines() -> Option<Vec<String>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-axww", "-o", "command="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
    )
}

/// the image path of every process this user can inspect.
#[cfg(windows)]
fn running_command_lines() -> Option<Vec<String>> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };

    // SAFETY: the snapshot and every process handle are closed below.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut images = Vec::new();
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
            if !process.is_null() {
                let mut path = [0u16; 32_768];
                let mut length = path.len() as u32;
                if QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    path.as_mut_ptr(),
                    &mut length,
                ) != 0
                {
                    images.push(String::from_utf16_lossy(&path[..length as usize]));
                }
                CloseHandle(process);
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        Some(images)
    }
}

#[cfg(not(any(unix, windows)))]
fn running_command_lines() -> Option<Vec<String>> {
    None
}

/// how a process may name files under `dir`: as zeron spawned it, and in its
/// canonical form, which windows reports for images even when the adapters
/// directory was reached through an 8.3 short name such as `RUNNER~1`.
fn install_path_prefixes(dir: &Path) -> Vec<String> {
    let with_separator = |path: &Path| {
        let path = path.display().to_string();
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        comparable_path(&format!("{path}{}", std::path::MAIN_SEPARATOR))
    };
    let mut prefixes = vec![with_separator(dir)];
    if let Ok(canonical) = std::fs::canonicalize(dir) {
        prefixes.push(with_separator(&canonical));
    }
    prefixes.dedup();
    prefixes
}

/// windows paths compare case-insensitively.
fn comparable_path(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// Whether the listing device has a pinned, explicitly installable archive.
pub fn can_install(harness: HarnessId) -> bool {
    harness == HarnessId::Antigravity && antigravity_archive().is_some()
}

/// Only an explicit Settings action may call this installer.
pub async fn install_harness(harness: HarnessId) -> Result<(), HarnessError> {
    let pin = (harness == HarnessId::Antigravity)
        .then(antigravity_archive)
        .flatten()
        .ok_or_else(|| {
            HarnessError::NotInstalled(
                "Set ANTIGRAVITY_ACP_EXECUTABLE to an installed ACP server".into(),
            )
        })?;
    crate::archive_install::ensure_installed(pin, "Antigravity").await?;
    Ok(())
}

/// User-global skill folders the server loads (`resolve_skills_paths`).
/// Shared discovery adds project `.gemini/skills` and `.agents/skills` using
/// the selected session's cwd.
pub(crate) fn antigravity_skill_dirs() -> Vec<PathBuf> {
    antigravity_paths::home()
        .map(|home| {
            vec![
                home.join("config").join("skills"),
                home.join("antigravity-cli").join("skills"),
            ]
        })
        .unwrap_or_default()
}

/// the pinned server keeps accepting `vertex-ai` for the method its
/// `initialize` advertises as `agent-platform`, so a settings file saved under
/// the old name still has to resolve.
const ANTIGRAVITY_AUTH_ALIASES: &[(&str, &str)] = &[("vertex-ai", "agent-platform")];

struct ConfiguredAuthMethod {
    /// what the settings file holds, so an error names what the user wrote.
    configured: String,
    /// the id `initialize` advertises for it.
    canonical: String,
}

impl ConfiguredAuthMethod {
    fn new(configured: String) -> Self {
        let canonical = ANTIGRAVITY_AUTH_ALIASES
            .iter()
            .find(|(alias, _)| *alias == configured)
            .map_or(configured.as_str(), |(_, canonical)| canonical)
            .to_owned();
        Self {
            configured,
            canonical,
        }
    }
}

#[derive(serde::Deserialize)]
struct AntigravitySettings {
    #[serde(default)]
    auth: Option<AntigravityAuthSettings>,
}

#[derive(serde::Deserialize)]
struct AntigravityAuthSettings {
    #[serde(default, rename = "type")]
    method: Option<String>,
}

fn configured_auth_method_in(path: &Path) -> Result<Option<ConfiguredAuthMethod>, HarnessError> {
    let settings = match std::fs::read_to_string(path) {
        Ok(settings) => settings,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(HarnessError::Protocol(format!(
                "could not read Antigravity auth settings at {}: {error}",
                path.display()
            )));
        }
    };
    let settings: AntigravitySettings = deser_hjson::from_str(&settings).map_err(|error| {
        HarnessError::Protocol(format!(
            "could not parse Antigravity auth settings at {}: {error}",
            path.display()
        ))
    })?;
    Ok(settings
        .auth
        .and_then(|auth| auth.method)
        .filter(|method| !method.is_empty())
        .map(ConfiguredAuthMethod::new))
}

/// Antigravity's `GEMINI_HOME`, resolved exactly as a launch resolves it —
/// the directory whose `antigravity-acp/` holds its settings and tokens.
pub fn antigravity_home() -> Result<PathBuf, HarnessError> {
    antigravity_paths::home()
}

/// The auth method Antigravity's server saved in `settings.json` (it records
/// every successful `authenticate`), canonicalized the way sign-in reads it.
/// `None` when nothing is saved or the file can't be read.
pub fn antigravity_saved_auth_method(home: &Path) -> Option<String> {
    configured_auth_method_in(&home.join("antigravity-acp").join("settings.json"))
        .ok()
        .flatten()
        .map(|method| method.canonical)
}

fn sign_in_auth_method(
    initialized: &Value,
    default_method: &str,
    configured_method: Option<&ConfiguredAuthMethod>,
) -> Result<String, HarnessError> {
    let available: Vec<&str> = initialized
        .get("authMethods")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|method| method.get("id").and_then(Value::as_str))
        .collect();
    let selected = configured_method.map_or(default_method, |method| method.canonical.as_str());
    if available.contains(&selected) {
        return Ok(selected.to_owned());
    }
    let (source, named) = match configured_method {
        Some(method) => ("configured", method.configured.as_str()),
        None => ("default", default_method),
    };
    Err(HarnessError::Protocol(format!(
        "Antigravity's {source} auth method {named} is not advertised by the server; available methods: {}",
        available.join(", ")
    )))
}

/// one command per `<dir>/<skill>/SKILL.md`, in folder order and
/// alphabetically within each folder; the first folder wins a repeated name.
fn skill_commands(dirs: &[PathBuf]) -> Vec<SlashCommand> {
    let mut commands: Vec<SlashCommand> = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut skill_files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("SKILL.md"))
            .filter(|path| path.is_file())
            .collect();
        skill_files.sort();
        for file in skill_files {
            let Some((name, description)) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|text| skill_frontmatter(&text))
            else {
                continue;
            };
            if commands.iter().any(|command| command.name == name) {
                continue;
            }
            commands.push(SlashCommand {
                name,
                description: first_sentence(&description),
                input_hint: None,
            });
        }
    }
    commands
}

/// `name` and `description` from a `SKILL.md` YAML frontmatter block,
/// including folded (`>`) or literal (`|`) multi-line descriptions.
fn skill_frontmatter(text: &str) -> Option<(String, String)> {
    let body = text.trim_start().strip_prefix("---")?;
    let end = body.find("\n---")?;
    let lines: Vec<&str> = body[..end].lines().collect();
    let field = |key: &str| -> Option<String> {
        let index = lines.iter().position(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.starts_with(':'))
        })?;
        let value = lines[index][key.len() + 1..].trim();
        let value = if matches!(value, "" | ">" | "|" | ">-" | "|-") {
            lines[index + 1..]
                .iter()
                .take_while(|line| line.starts_with(' ') || line.starts_with('\t'))
                .map(|line| line.trim())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            value.trim_matches(|c| c == '"' || c == '\'').to_owned()
        };
        Some(value)
    };
    let name = field("name").filter(|name| !name.is_empty())?;
    Some((name, field("description").unwrap_or_default()))
}

/// skill descriptions are model-facing paragraphs; a picker row only has room
/// for the opening sentence.
fn first_sentence(text: &str) -> String {
    let text = text.trim();
    match text.find(". ") {
        Some(end) => text[..=end].to_owned(),
        None => text.to_owned(),
    }
}

/// the registry launches linux builds with an empty `--uid`, which keeps a
/// root-started server running as the invoking user.
const ANTIGRAVITY_LINUX_ARGS: &[&str] = &["--uid="];

fn antigravity_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Antigravity,
        display_name: "Antigravity",
        executable: "agy_acp_server",
        env_override: "ANTIGRAVITY_ACP_EXECUTABLE",
        args: if cfg!(target_os = "linux") {
            ANTIGRAVITY_LINUX_ARGS
        } else {
            &[]
        },
        npm_package: None,
        archive: antigravity_archive(),
        extra_paths: Vec::new,
        cli_executable: "agy_acp_server",
        cli_extra_paths: Vec::new,
        install_hint: "Install Antigravity to enable, or set ANTIGRAVITY_ACP_EXECUTABLE to its ACP server",
        models: || {
            use ReasoningLevel::{High, Low, Medium};
            vec![
                Model {
                    id: "gemini-3.7-flash".into(),
                    label: "Gemini 3.7 Flash".into(),
                    description: None,
                    reasoning_levels: vec![Low, Medium, High],
                    options: Vec::new(),
                    readiness: Default::default(),
                },
                Model {
                    id: "gemini-3.1-pro".into(),
                    label: "Gemini 3.1 Pro".into(),
                    description: None,
                    reasoning_levels: vec![Low, High],
                    options: Vec::new(),
                    readiness: Default::default(),
                },
            ]
        },
        // No preemption: agy_acp_server 1.1.1 never answers a prompt (or any
        // later one) when a cancel lands as it starts replying after a tool
        // (verified on the wire). Steers wait for the turn end instead.
        steering_mode: SteeringMode::TurnBoundary,
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The agent process is likely wedged.",
        effort_in_model_id: true,
        // the personal oauth method is only the first-run default; sign-in
        // preserves any method already selected in antigravity's settings.
        auth_method: Some("oauth-personal"),
        skill_dirs: antigravity_skill_dirs,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn omp_install_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        paths.push(home.join(".local").join("bin").join("omp"));
        paths.push(home.join(".bun").join("bin").join("omp"));
        paths.push(home.join(".npm-global").join("bin").join("omp"));
    }
    paths.push(PathBuf::from("/opt/homebrew/bin/omp"));
    paths.push(PathBuf::from("/usr/local/bin/omp"));
    paths
}

const OMP_REASONING_LEVELS: &[ReasoningLevel] = &[
    ReasoningLevel::Minimal,
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
    ReasoningLevel::XHigh,
    ReasoningLevel::Max,
];

fn omp_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Omp,
        display_name: "Oh My Pi",
        executable: "omp",
        env_override: "OMP_ACP_EXECUTABLE",
        args: &["acp"],
        npm_package: None,
        archive: None,
        extra_paths: omp_install_paths,
        cli_executable: "omp",
        cli_extra_paths: omp_install_paths,
        install_hint: "Oh My Pi (`omp`; searched PATH, the login shell's PATH, ~/.local/bin, \
             ~/.bun/bin, ~/.npm-global/bin, /opt/homebrew/bin, and /usr/local/bin; install \
             with `brew install can1357/tap/omp` or `curl -fsSL https://omp.sh/install | sh`; \
             set OMP_ACP_EXECUTABLE to override)",
        // OMP advertises the configured provider/model catalog during
        // `session/new`; governed discovery uses these credential-blind rows,
        // while a direct live probe supersedes them when it is available.
        models: || {
            crate::governed_catalog::catalog_for_harness(
                crate::governed_catalog::GovernedHarness::Omp,
                Vec::new(),
            )
        },
        // OMP exposes standard ACP cancellation but no mid-turn steering
        // extension; queued steering therefore lands at the next boundary.
        steering_mode: SteeringMode::TurnBoundary,
        reasoning_levels: OMP_REASONING_LEVELS,
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The OMP ACP server is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn openrouter_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::OpenRouter,
        display_name: "OpenRouter (Company OS)",
        // The governed broker resolves this adapter from HSMII_HOME. These
        // fields are still explicit so a direct/local constructor can never
        // be mistaken for the brokered lane.
        executable: "hsm_acp",
        env_override: "HSM_ACP_EXECUTABLE",
        args: &[],
        npm_package: None,
        archive: None,
        extra_paths: company_os_acp_paths,
        cli_executable: "hsm_acp",
        cli_extra_paths: company_os_acp_paths,
        install_hint: "hsm_acp (the Company OS OpenRouter adapter; set HSMII_HOME or HSM_ACP_EXECUTABLE)",
        models: || {
            crate::governed_catalog::catalog_for_harness(
                crate::governed_catalog::GovernedHarness::OpenRouter,
                Vec::new(),
            )
        },
        steering_mode: SteeringMode::TurnBoundary,
        reasoning_levels: &[],
        prompt_transform: identity_transform,
        effort_values: default_effort_values,
        ladder_extras: &[],
        prompt_complete_extension: false,
        prompt_stall: None,
        stall_hint: "The Company OS OpenRouter adapter is likely wedged.",
        effort_in_model_id: false,
        auth_method: None,
        skill_dirs: Vec::new,
        hidden_commands: &[],
        drops_unstarted_cancelled_prompt: false,
    }
}

fn governed_catalog(harness: HarnessId, discovered: Vec<Model>) -> Vec<Model> {
    let harness = match harness {
        HarnessId::OpenRouter => crate::governed_catalog::GovernedHarness::OpenRouter,
        HarnessId::Pi => crate::governed_catalog::GovernedHarness::Pi,
        HarnessId::Omp => crate::governed_catalog::GovernedHarness::Omp,
        HarnessId::CompanyOs => {
            return crate::governed_catalog::company_os_catalog(
                (company_os_spec().models)(),
                discovered,
            );
        }
        _ => return Vec::new(),
    };
    crate::governed_catalog::catalog_for_harness(harness, discovered)
}

fn canonical_openrouter_model_for_omp(model: &str) -> String {
    let model = model.trim();
    if model.starts_with("openrouter/") {
        model.to_owned()
    } else {
        format!("openrouter/{model}")
    }
}

fn company_tenant_context_requires_login(error: &str) -> bool {
    const DEFINITIVE_AUTH_FAILURES: &[&str] = &[
        " is not configured",
        " must be ",
        "rejected the principal authorization",
        "This device is no longer authorized for the selected company",
        "returned invalid authorization metadata",
        "mismatched principal authorization",
        "principal has no active role",
        "company-context check returned HTTP 401",
        "company-context check returned HTTP 403",
        "company context contradicts the active tenant",
        "active Company OS selection",
        "tenant principal binding",
    ];

    DEFINITIVE_AUTH_FAILURES
        .iter()
        .any(|marker| error.contains(marker))
}

fn decorate_company_tenant_context(
    mut models: Vec<Model>,
    context: Result<(VerifiedCompanyAuthorization, String), String>,
) -> Vec<Model> {
    match context {
        Ok((authorization, display_name)) => {
            let short_company_id = authorization
                .company_id
                .split('-')
                .next()
                .unwrap_or(&authorization.company_id);
            let tenant = format!(
                "Working in: {display_name} · tenant {short_company_id} · {} ({})",
                authorization.principal, authorization.role
            );
            for model in &mut models {
                model.description = Some(match model.description.take() {
                    Some(description) if !description.trim().is_empty() => {
                        format!("{description} · {tenant}")
                    }
                    _ => tenant.clone(),
                });
            }
        }
        Err(error) => {
            let requires_login = company_tenant_context_requires_login(&error);
            let message = if requires_login {
                format!("Company OS tenant authorization unavailable: {error}")
            } else {
                format!("Company OS tenant check temporarily unavailable: {error}")
            };
            for model in &mut models {
                model.readiness = if requires_login {
                    ModelReadiness::LoginRequired {
                        message: message.clone(),
                    }
                } else {
                    ModelReadiness::Unknown {
                        message: message.clone(),
                    }
                };
                model.description = Some(match model.description.take() {
                    Some(description) if !description.trim().is_empty() => {
                        format!(
                            "{description} · Company OS {}",
                            if requires_login {
                                "tenant authorization required"
                            } else {
                                "temporarily unavailable"
                            }
                        )
                    }
                    _ => format!(
                        "Company OS {}",
                        if requires_login {
                            "tenant authorization required"
                        } else {
                            "temporarily unavailable"
                        }
                    ),
                });
            }
        }
    }
    models
}

/// how long a sign-in may wait on the browser: the antigravity server gives
/// its loopback redirect 300s, plus room for the token exchange.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(330);
/// sign-out is local credential removal; this bound covers the server's cold
/// start.
const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(30);

/// How [`AcpHarness::sign_in_with`] runs the agent's own sign-in.
#[derive(Debug, Clone, Default)]
pub struct SignInOptions {
    /// `$BROWSER` for the agent: a no-op keeps it from opening a second tab
    /// when the caller opens the reported url itself; a recording script
    /// captures a url the agent never prints.
    pub browser: Option<PathBuf>,
    /// The `authenticate` method, overriding the spec's default — Devin has
    /// no default (`devin-browser` is its browser sign-in).
    pub method: Option<String>,
    /// Extra environment. A throwaway data home (`XDG_DATA_HOME`, …) lands a
    /// NEW login there, leaving the live one untouched.
    pub env: Vec<(String, std::ffi::OsString)>,
    /// Which printed urls are the sign-in page. `None` = the first url the
    /// agent prints (Antigravity prints nothing else); a filter keeps a url
    /// in some unrelated handshake field from being announced instead.
    pub url_filter: Option<fn(&str) -> bool>,
}

/// milestones of [`AcpHarness::sign_in`] a caller can surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInProgress {
    /// the server is being downloaded before sign-in can start.
    /// the agent is waiting on the user at this sign-in url.
    OpenBrowser(String),
}

fn sign_in_url(line: &str) -> Option<String> {
    let start = [line.find("https://"), line.find("http://")]
        .into_iter()
        .flatten()
        .min()?;
    let url = line[start..]
        .split_whitespace()
        .next()?
        .trim_end_matches(['.', ',', ';', ')', ']', '}']);
    reqwest::Url::parse(url).ok().map(|url| url.to_string())
}

/// Background-install managed npm adapters for agents whose CLI is present
/// on this device, so a first chat never pays (or trips over) an npm run.
/// Skips agents whose adapter is already resolvable; failures are logged and
/// retried on the next daemon start or blocking launch. A no-op outside a
/// tokio runtime. Archive-distributed servers require explicit installation.
pub fn prewarm_managed_adapters() {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    for spec in [grok_spec()] {
        let Some(pkg) = spec.npm_package else {
            continue;
        };
        let pin = crate::adapter_install::NpmPin::parse(pkg);
        if find_on_paths(spec.executable, (spec.extra_paths)()).is_some()
            || crate::adapter_install::installed_entry(&pin, spec.executable).is_some()
            || find_on_paths(spec.cli_executable, (spec.cli_extra_paths)()).is_none()
            || crate::adapter_install::find_npm().is_none()
        {
            continue;
        }
        let (bin_name, display_name) = (spec.executable, spec.display_name);
        handle.spawn(async move {
            match crate::adapter_install::ensure_installed(pin, bin_name, display_name).await {
                Ok(entry) => tracing::info!(
                    target: "zeron_harness::adapter_install",
                    adapter = %entry.display(),
                    "prewarmed {display_name} ACP adapter"
                ),
                Err(e) => tracing::warn!(
                    target: "zeron_harness::adapter_install",
                    "prewarm of the {display_name} ACP adapter failed: {e}"
                ),
            }
        });
    }
}

/// A resolved launch: a concrete program, or a managed npm adapter that may
/// still need installing (see [`AcpHarness::resolve_program`]).
enum Launch {
    Program(PathBuf, Vec<String>),
    Managed {
        pin: crate::adapter_install::NpmPin,
        bin_name: &'static str,
        args: Vec<String>,
    },
    Archive {
        entry: PathBuf,
        args: Vec<String>,
    },
}

/// The ACP harness. Construct with [`AcpHarness::grok`]; tests point it at a
/// fake agent with [`AcpHarness::with_executable`].
pub struct AcpHarness {
    spec: AcpAgentSpec,
    /// `Some` means the selected provider is only allowed to launch through
    /// the Company OS broker. `None` preserves the explicit local/dev ACP
    /// constructors (and the dedicated Company OS harness).
    governed_provider: Option<HarnessId>,
    executable: Option<PathBuf>,
    /// Override of the agent's on-disk sessions root (grok's
    /// `~/.grok/sessions`), where subagent transcripts are tailed from.
    sessions_root: Option<PathBuf>,
    /// Grace between `session/cancel` and SIGTERM.
    interrupt_grace: Duration,
    /// Grace between SIGTERM and SIGKILL.
    kill_grace: Duration,
    /// Bound on the initialize → session handshake; a hang past it errors the
    /// run instead of spinning "Working" forever.
    handshake_timeout: Duration,
    /// Bound on the initialize → session/new probe used to populate the model
    /// picker. OpenCode shares this with its real startup budget because both
    /// paths wait for the same plugin-heavy boot.
    model_discovery_timeout: Duration,
    /// Discovery result cache: the advertised commands survive across calls.
    commands: tokio::sync::OnceCell<Vec<SlashCommand>>,
    /// Retain successful catalogs per credential/binary context through outages.
    models_cache: crate::catalog::Catalog,
    workspace_commands: crate::skills::CommandDiscovery,
    devin_models: std::sync::Arc<devin_models::Catalog>,
}

/// The only environment contract a provider broker receives. The values are
/// all non-secret, server-owned grant metadata; provider credentials, bearer
/// tokens, and the ACP authority handoff are intentionally absent.
fn broker_environment(
    grant: &CompanyOsRuntimeGrant,
    run_capability_verifying_key: &[u8],
    device_issued_task_binding: bool,
) -> Vec<(String, String)> {
    let mut environment = vec![
        (
            "COMPANY_OS_BROKER_PROVIDER".to_owned(),
            grant.provider.clone(),
        ),
        (
            "COMPANY_OS_BROKER_COMPANY_ID".to_owned(),
            grant.company_id.clone(),
        ),
        (
            "COMPANY_OS_BROKER_PRINCIPAL".to_owned(),
            grant.principal.clone(),
        ),
        ("COMPANY_OS_BROKER_SCOPES".to_owned(), grant.scopes.clone()),
        ("COMPANY_OS_BROKER_RUN_ID".to_owned(), grant.run_id.clone()),
        (
            "COMPANY_OS_BROKER_RUN_GRANT".to_owned(),
            grant.signed_payload.clone(),
        ),
        (
            "COMPANY_OS_BROKER_RUN_GRANT_SIGNATURE".to_owned(),
            grant.signature.clone(),
        ),
        (
            "HSM_RUN_CAPABILITY_VERIFYING_KEY".to_owned(),
            company_os_run_capability::encode_base64_key_material(run_capability_verifying_key),
        ),
        (
            "COMPANY_OS_BROKER_MCP_TOOLS".to_owned(),
            grant.mcp_tools.join(","),
        ),
        (
            "COMPANY_OS_BROKER_MODEL".to_owned(),
            grant.host_model_binding.effective_model.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_SCHEMA".to_owned(),
            grant.host_model_binding.schema.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_PROVIDER".to_owned(),
            grant.host_model_binding.provider.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_MODEL".to_owned(),
            grant.host_model_binding.model.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_SOURCE".to_owned(),
            grant.host_model_binding.source.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_AUTHORITY".to_owned(),
            grant.host_model_binding.attestation.authority.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_REFERENCE".to_owned(),
            grant.host_model_binding.attestation.reference.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_FALLBACK_POLICY".to_owned(),
            grant.host_model_binding.fallback_policy.clone(),
        ),
        (
            "COMPANY_OS_BROKER_HOST_MODEL_BINDING_EFFECTIVE_MODEL".to_owned(),
            grant.host_model_binding.effective_model.clone(),
        ),
    ];
    if device_issued_task_binding {
        environment.push((
            "COMPANY_OS_BROKER_DESKTOP_AGENT_PRINCIPAL".to_owned(),
            grant.principal.clone(),
        ));
    }
    if let Some(version) = grant.policy_version.as_deref().filter(|v| !v.is_empty()) {
        environment.push((
            "COMPANY_OS_BROKER_POLICY_VERSION".to_owned(),
            version.to_owned(),
        ));
    }
    environment
}

/// Non-secret launch context for the direct Company OS harness: the verified
/// identity handoff plus the company's governance-adopted chat model, if one
/// has been adopted through the model-governance parity gate.
struct CompanyOsLaunch {
    authorization: VerifiedCompanyAuthorization,
    governed_model: Option<String>,
}

/// The environment contract the direct Company OS ACP child receives: the
/// response-derived identity handoff and, when the company has adopted one,
/// the complete non-secret host-model binding. Setting the binding here makes
/// the adopted model beat both the desktop's ambient environment and the
/// launcher's env file, so "selected by governed Company OS policy" is
/// enforced, not aspirational.
fn company_os_environment(launch: &CompanyOsLaunch) -> Vec<(String, String)> {
    let mut environment = vec![
        (
            "HSM_ACP_VERIFIED_COMPANY_ID".to_owned(),
            launch.authorization.company_id.clone(),
        ),
        (
            "HSM_ACP_VERIFIED_PRINCIPAL".to_owned(),
            launch.authorization.principal.clone(),
        ),
        (
            "HSM_ACP_VERIFIED_SCOPES".to_owned(),
            launch.authorization.scopes.clone(),
        ),
    ];
    if let Some(model) = launch
        .governed_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        environment.push(("HSM_ACP_VERIFIED_MODEL".to_owned(), model.to_owned()));
        if let Ok(binding) = HostModelBinding::company_adopted_fallback(model)
            && let Ok(serialized) = serde_json::to_string(&binding)
        {
            environment.push(("HSM_ACP_VERIFIED_HOST_MODEL_BINDING".to_owned(), serialized));
        }
    }
    environment
}

/// Host-only state for one admitted provider run. The binding contains the
/// transport secrets needed for Company OS receipts and never enters the
/// broker environment.
struct GovernedRuntime {
    binding: CompanyOsBinding,
    device_issued_task_binding: bool,
    grant_file: Option<crate::run_grant_file::RunGrantFile>,
    // Shared receipt code borrows this runtime across awaits. The mutex makes
    // the container Sync; polling uses exclusive get_mut, never a lock guard.
    renewal: Option<
        std::sync::Mutex<
            BoxFuture<'static, Result<(CompanyOsBinding, CompanyOsRuntimeGrant), String>>,
        >,
    >,
    renewal_retry_at: Option<tokio::time::Instant>,
    grant: CompanyOsRuntimeGrant,
    /// Absolute path to the same broker that launched the admitted provider.
    /// Standard ACP adapters use it for the run-scoped Company OS MCP sidecar.
    broker_executable: PathBuf,
}

impl GovernedRuntime {
    fn renewal_deadline(&self) -> Option<tokio::time::Instant> {
        self.grant_file.as_ref()?;
        if self.renewal.is_some() {
            return None;
        }
        if let Some(retry) = self.renewal_retry_at {
            return Some(retry);
        }
        let remaining = self
            .grant
            .expires_at_unix
            .saturating_sub(runtime_epoch()?)
            .saturating_sub(120)
            .max(0);
        Some(tokio::time::Instant::now() + Duration::from_secs(remaining.min(3600) as u64))
    }

    fn start_renewal_if_due(&mut self) {
        if self.grant_file.is_none()
            || self.renewal.is_some()
            || self
                .renewal_retry_at
                .is_some_and(|deadline| deadline > tokio::time::Instant::now())
            || runtime_epoch().is_some_and(|now| self.grant.expires_at_unix > now + 120)
        {
            return;
        }
        let previous = self.grant.clone();
        let expected_device_issued = self.device_issued_task_binding;
        self.renewal = Some(std::sync::Mutex::new(Box::pin(async move {
            let selected = CompanyOsBinding::from_environment()?;
            if selected.company_id != previous.company_id {
                return Err("The selected company changed; start a new turn to reconnect".into());
            }
            let (binding, device_issued) = selected.for_task_runtime().await?;
            if device_issued != expected_device_issued {
                return Err(
                    "Company OS runtime renewal changed the admitted authorization source".into(),
                );
            }
            let grant = binding.renew_provider_runtime(&previous).await?;
            Ok((binding, grant))
        })));
    }

    fn finish_renewal(
        &mut self,
        result: Result<(CompanyOsBinding, CompanyOsRuntimeGrant), String>,
    ) -> Result<(), String> {
        self.renewal = None;
        if runtime_epoch().is_none_or(|now| self.grant.expires_at_unix <= now) {
            return Err("Company OS run authority expired while renewal was unavailable; reconnect when Company OS is available".into());
        }
        match result {
            Ok((binding, grant)) => {
                self.grant_file
                    .as_ref()
                    .ok_or("Company OS private run authority is unavailable")?
                    .write(&grant)?;
                self.binding = binding;
                self.grant = grant;
                self.renewal_retry_at = None;
                Ok(())
            }
            Err(error) => {
                if let Some(delay) = runtime_renewal_retry_after(
                    &error,
                    self.grant.expires_at_unix,
                    runtime_epoch().unwrap_or(i64::MAX),
                ) {
                    tracing::warn!(%error, "Company OS renewal will retry while the existing grant remains valid");
                    self.renewal_retry_at = Some(tokio::time::Instant::now() + delay);
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn renew_if_due(&mut self) -> Result<(), String> {
        self.start_renewal_if_due();
        if let Some(renewal) = self.renewal.take() {
            let result = renewal
                .into_inner()
                .map_err(|_| "Company OS renewal state is unavailable")?
                .await;
            self.finish_renewal(result)?;
        }
        if runtime_epoch().is_none_or(|now| self.grant.expires_at_unix <= now) {
            return Err("Company OS run authority expired while renewal was unavailable; reconnect when Company OS is available".into());
        }
        Ok(())
    }
}

fn runtime_epoch() -> Option<i64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs() as i64)
}

fn runtime_renewal_retry_after(error: &str, expires_at: i64, now: i64) -> Option<Duration> {
    let remaining = expires_at.saturating_sub(now);
    (remaining > 0 && temporary_runtime_renewal_failure(error))
        .then(|| Duration::from_secs(remaining.min(15) as u64))
}

fn temporary_runtime_renewal_failure(error: &str) -> bool {
    error == "Company OS runtime renewal is temporarily unavailable"
        || error.starts_with("Company OS access renewal is temporarily unavailable")
        || error.starts_with("Company OS device key is temporarily unavailable")
        || error.starts_with("Company OS authorization check failed:")
        || error
            .strip_prefix("Company OS authorization check returned HTTP ")
            .and_then(|status| status.parse::<u16>().ok())
            .is_some_and(|status| status == 429 || (500..600).contains(&status))
}

fn runtime_broker_environment(
    runtime: &GovernedRuntime,
) -> Result<Vec<(String, String)>, HarnessError> {
    let mut environment = broker_environment(
        &runtime.grant,
        &runtime.binding.run_capability_verifying_key,
        runtime.device_issued_task_binding,
    );
    if let Some(file) = &runtime.grant_file {
        let path = file.path().to_str().ok_or_else(|| {
            HarnessError::Protocol("Company OS run authority path is not valid UTF-8".into())
        })?;
        environment.push(("COMPANY_OS_BROKER_RUN_GRANT_FILE".into(), path.into()));
    }
    Ok(environment)
}

async fn ensure_current_runtime(
    runtime: Option<&mut GovernedRuntime>,
    event_tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>,
    session_id: &str,
    interrupt: &CancellationToken,
) -> Result<(), &'static str> {
    let Some(runtime) = runtime else {
        return Ok(());
    };
    let remaining = runtime
        .grant
        .expires_at_unix
        .saturating_sub(runtime_epoch().unwrap_or(i64::MAX))
        .max(0) as u64;
    match crate::run_renewal::wait_for_renewal(
        runtime.renew_if_due(),
        Duration::from_secs(remaining.min(120)),
        interrupt,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(crate::run_renewal::RenewalStopped::Cancelled) => {
            let _ = send(
                event_tx,
                AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: Some(session_id.into()),
                    error_class: None,
                },
            )
            .await;
            Err("cancelled")
        }
        Err(stopped) => {
            let error = match stopped {
                crate::run_renewal::RenewalStopped::Refused(error) => error,
                _ => "Company OS run authority expired while renewal was unavailable; reconnect when Company OS is available".into(),
            };
            runtime_renewal_error(event_tx, session_id, error).await;
            Err("authorization_error")
        }
    }
}

async fn runtime_renewal_error(
    event_tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>,
    session_id: &str,
    error: String,
) {
    let _ = send(
        event_tx,
        AgentEvent::Error {
            message: error.clone(),
        },
    )
    .await;
    let _ = send(
        event_tx,
        AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: Some(error),
            session_id: Some(session_id.into()),
            error_class: None,
        },
    )
    .await;
}

/// Build the protocol-defined stdio MCP descriptor for an admitted provider.
/// The descriptor carries only non-secret grant metadata; the broker resolves
/// protected Company OS auth files after the adapter launches it. OpenRouter
/// keeps its existing internal bridge because `hsm_acp` owns provider tool
/// execution and does not consume client-supplied ACP MCP descriptors. Pi's
/// pinned ACP adapter also does not wire those descriptors through, so its
/// broker provisions the supported pi-mcp-adapter extension instead.
fn governed_mcp_servers(runtime: Option<&GovernedRuntime>) -> Result<Vec<Value>, HarnessError> {
    let Some(runtime) = runtime else {
        return Ok(Vec::new());
    };
    if matches!(runtime.grant.provider.as_str(), "openrouter" | "pi") {
        return Ok(Vec::new());
    }
    let command = runtime.broker_executable.to_str().ok_or_else(|| {
        HarnessError::Protocol("Company OS provider broker path is not valid UTF-8".into())
    })?;
    let env = runtime_broker_environment(runtime)?
        .into_iter()
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect::<Vec<_>>();
    let desktop = desktop_control::descriptor(runtime, command, &env);
    let mut descriptors = vec![json!({
        "name": "company-os",
        "command": command,
        "args": ["--mcp"],
        "env": env,
    })];
    descriptors.extend(desktop);
    Ok(descriptors)
}

fn require_company_os_run_model(launch: Option<&CompanyOsLaunch>) -> Result<(), HarnessError> {
    if launch.is_none_or(|launch| launch.governed_model.is_none()) {
        return Err(HarnessError::Protocol(
            "Company OS run requires an authenticated governed model binding; ambient local provider fallback is refused".into(),
        ));
    }
    Ok(())
}

impl AcpHarness {
    fn with_spec(spec: AcpAgentSpec) -> Self {
        Self {
            spec,
            governed_provider: None,
            executable: None,
            sessions_root: None,
            interrupt_grace: Duration::from_secs(2),
            kill_grace: Duration::from_secs(3),
            // Generous: the handshake is local work for every agent
            // (session/load replays from disk), so a hang past this is a
            // wedged agent, not a slow one.
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            model_discovery_timeout: DEFAULT_MODEL_DISCOVERY_TIMEOUT,
            commands: tokio::sync::OnceCell::new(),
            models_cache: crate::catalog::Catalog::default(),
            workspace_commands: crate::skills::CommandDiscovery::default(),
            devin_models: Default::default(),
        }
    }

    /// Company OS' governed ACP boundary. The host verifies authority before
    /// launch; no bearer or principal token is sent in ACP frames or args.
    /// The default policy choice uses OMP's proven OpenRouter/Ox tool adapter
    /// while Company OS remains the admission, MCP, approval, and receipt
    /// authority.
    pub fn company_os() -> Self {
        let mut harness = Self::with_spec(company_os_spec());
        harness.governed_provider = Some(HarnessId::Omp);
        harness
    }

    /// Construct a provider slot whose execution must cross the Company OS
    /// broker. The provider id remains visible to the picker, but the direct
    /// provider CLI is never the launch target for this constructor.
    pub fn governed(provider: HarnessId) -> Option<Self> {
        let mut harness = match provider {
            HarnessId::ClaudeCode => Self::claude(),
            HarnessId::Codex => Self::codex(),
            HarnessId::Pi => Self::pi(),
            HarnessId::Omp => Self::omp(),
            HarnessId::OpenRouter => Self::with_spec(openrouter_spec()),
            _ => return None,
        };
        // The standalone HSM OpenRouter ACP adapter can complete a provider
        // stream without content or tool calls. OMP's OpenRouter adapter has
        // proven tool continuation behavior, so the visible governed
        // OpenRouter card uses that compatibility runtime while preserving its
        // own picker identity.
        harness.governed_provider = Some(if provider == HarnessId::OpenRouter {
            HarnessId::Omp
        } else {
            provider
        });
        Some(harness)
    }

    /// Claude Code over ACP — the org-maintained `claude-agent-acp` adapter
    /// on the Claude Agent SDK.
    pub fn claude() -> Self {
        Self::with_spec(claude_spec())
    }

    /// Codex over ACP — the org-maintained `codex-acp` adapter wrapping the
    /// codex app-server.
    pub fn codex() -> Self {
        Self::with_spec(codex_spec())
    }

    /// Cursor Agent (`cursor-agent acp`) — Cursor's native ACP server.
    pub fn cursor() -> Self {
        Self::with_spec(cursor_spec())
    }

    /// Devin (`devin acp`) — Cognition's native ACP server.
    pub fn devin() -> Self {
        Self::with_spec(devin_spec())
    }

    /// Grok Build (`grok agent stdio`) — xAI's native ACP agent.
    pub fn grok() -> Self {
        Self::with_spec(grok_spec())
    }

    /// Hermes Agent (`hermes acp`) — Nous Research's native ACP server.
    pub fn hermes() -> Self {
        Self::with_spec(hermes_spec())
    }

    /// google antigravity over its acp server (`agy_acp_server`).
    pub fn antigravity() -> Self {
        Self::with_spec(antigravity_spec())
            .with_model_discovery_timeout(ANTIGRAVITY_DISCOVERY_TIMEOUT)
    }

    /// sign the agent out with acp `logout`, clearing the credentials its
    /// sign-in stored.
    pub async fn sign_out(&self) -> Result<(), HarnessError> {
        let home = std::env::var("HOME").ok();
        let (_scratch, mut child, _stderr, sign_in_prompted) =
            self.spawn_agent(home.as_deref(), false, &[], None).await?;
        let (client, mut incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => {
                client_with_sign_in_prompt(stdin, stdout, self.spec.id, &sign_in_prompted)
            }
            _ => {
                child.shutdown(self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let flow = async {
            client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            request_draining(&client, &mut incoming, "logout", json!({})).await
        };
        let result = tokio::time::timeout(SIGN_OUT_TIMEOUT, flow).await;
        child.shutdown(self.kill_grace).await;
        match result {
            Ok(outcome) => outcome.map(|_| ()),
            Err(_) => Err(HarnessError::Protocol(format!(
                "{} sign-out did not finish within {}s",
                self.spec.display_name,
                SIGN_OUT_TIMEOUT.as_secs()
            ))),
        }
    }

    /// run the agent's own sign-in outside any chat: install the server if
    /// needed, then `authenticate` with the spec's method. The server opens
    /// the sign-in page through `browser` (`$BROWSER`), so a caller that opens
    /// the reported url itself can pass a no-op to avoid a second tab.
    pub async fn sign_in(
        &self,
        browser: Option<PathBuf>,
        on_progress: impl Fn(SignInProgress) + Send + Sync + 'static,
    ) -> Result<(), HarnessError> {
        self.sign_in_with(
            SignInOptions {
                browser,
                ..Default::default()
            },
            on_progress,
        )
        .await
    }

    /// [`Self::sign_in`] with an explicit method, extra environment and url
    /// filter (see [`SignInOptions`]).
    pub async fn sign_in_with(
        &self,
        options: SignInOptions,
        on_progress: impl Fn(SignInProgress) + Send + Sync + 'static,
    ) -> Result<(), HarnessError> {
        let SignInOptions {
            browser,
            method,
            env,
            url_filter,
        } = options;
        let display_name = self.spec.display_name;
        let Some(default_method) = method.as_deref().or(self.spec.auth_method) else {
            return Err(HarnessError::Protocol(format!(
                "{display_name} has no sign-in flow"
            )));
        };
        let accept_url = move |url: &str| url_filter.is_none_or(|accept| accept(url));
        let (exe, args) = self.resolve_program(false).await?;
        let gemini_home = (self.spec.id == HarnessId::Antigravity)
            .then(antigravity_paths::home)
            .transpose()?;
        let configured_method = gemini_home
            .as_ref()
            .map(|home| {
                configured_auth_method_in(&home.join("antigravity-acp").join("settings.json"))
            })
            .transpose()?
            .flatten();
        let mut cmd = Command::new(&exe);
        cmd.args(args);
        crate::compose_child_path(&mut cmd, &exe);
        self.configure_adapter_environment(&mut cmd, &exe);
        if let Some(home) = std::env::var_os("HOME") {
            cmd.current_dir(home);
        }
        if let Some(home) = gemini_home {
            cmd.env("GEMINI_HOME", home);
        }
        if let Some(browser) = browser {
            cmd.env("BROWSER", browser);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let scratch = self.adapter_scratch()?;
        if let Some(dir) = &scratch {
            dir.apply(&mut cmd);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                HarnessError::NotInstalled(crate::executable::binary_hint(&exe))
            } else {
                HarnessError::Io(e)
            }
        })?;
        let on_progress = std::sync::Arc::new(on_progress);
        let announced = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(stderr) = child.stderr.take() {
            let on_progress = on_progress.clone();
            let announced = announced.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    // Sign-in output carries authorize urls and device codes.
                    tracing::debug!(
                        target: "zeron_harness::acp",
                        "sign-in stderr: {}",
                        crate::redact::redact_output(&line)
                    );
                    if let Some(url) = sign_in_url(&line).filter(|url| accept_url(url))
                        && !announced.swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        on_progress(SignInProgress::OpenBrowser(url));
                    }
                }
            });
        }
        let (client, mut incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => RpcClient::with_stdout_observer(
                stdin,
                stdout,
                Some(Box::new(move |line| {
                    if let Some(url) = sign_in_url(line).filter(|url| accept_url(url))
                        && !announced.swap(true, std::sync::atomic::Ordering::AcqRel)
                    {
                        on_progress(SignInProgress::OpenBrowser(url));
                    }
                })),
            ),
            _ => {
                shutdown_child(&mut child, self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let flow = async {
            let initialized = client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            let method =
                sign_in_auth_method(&initialized, default_method, configured_method.as_ref())?;
            request_draining(
                &client,
                &mut incoming,
                "authenticate",
                json!({ "methodId": method }),
            )
            .await
        };
        let result = tokio::time::timeout(SIGN_IN_TIMEOUT, flow).await;
        shutdown_child(&mut child, self.kill_grace).await;
        match result {
            Ok(outcome) => outcome.map(|_| ()),
            Err(_) => Err(HarnessError::Protocol(format!(
                "{display_name} sign-in did not finish within {} minutes",
                SIGN_IN_TIMEOUT.as_secs() / 60
            ))),
        }
    }

    /// Oh My Pi (`omp acp`) through its first-party native ACP server.
    pub fn omp() -> Self {
        Self::with_spec(omp_spec())
    }

    /// The Pi coding agent through its native ACP server (kept for the
    /// governed provider slot; direct launch routes through OMP's adapter).
    pub fn pi() -> Self {
        Self::with_spec(pi_spec())
    }

    /// Use a fixed agent binary instead of PATH/known-location resolution.
    pub fn with_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = Some(path.into());
        self
    }

    /// Test seam: tail subagent transcripts from this sessions root instead
    /// of the agent's real one (`~/.grok/sessions`).
    #[doc(hidden)]
    pub fn with_sessions_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.sessions_root = Some(root.into());
        self
    }

    /// Tune the interrupt→SIGTERM→SIGKILL escalation timing.
    pub fn with_graces(mut self, interrupt_grace: Duration, kill_grace: Duration) -> Self {
        self.interrupt_grace = interrupt_grace;
        self.kill_grace = kill_grace;
        self
    }

    /// Tune the handshake bound (tests shrink it; default 120s).
    pub fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// Test seam exposing the complete launch contract. Governed providers
    /// return the Company OS broker plus its provider/protocol arguments;
    /// direct constructors return their native ACP command.
    #[doc(hidden)]
    pub fn launch_command(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
        match self.resolve_launch()? {
            Launch::Program(program, args) => Ok((program, args)),
            Launch::Managed {
                pin,
                bin_name,
                args,
            } => {
                let entry = crate::adapter_install::installed_entry(&pin, bin_name)
                    .or_else(crate::adapter_install::find_npm)
                    .ok_or_else(|| HarnessError::NotInstalled(self.spec.install_hint.into()))?;
                Ok((entry, args))
            }
            Launch::Archive { entry, args } => Ok((entry, args)),
        }
    }

    /// Tune the model-probe bound (tests shrink it; OpenCode defaults to the
    /// same five-minute, environment-overridable budget as its real startup).
    #[doc(hidden)]
    pub fn with_model_discovery_timeout(mut self, timeout: Duration) -> Self {
        self.model_discovery_timeout = timeout;
        self
    }

    /// Test seam: the program `run` would spawn (the adapter binary, or —
    /// for a managed npm adapter — its installed entry, else npm as the
    /// installer that would run first).
    #[doc(hidden)]
    pub fn launch_program(&self) -> Result<PathBuf, HarnessError> {
        match self.resolve_launch()? {
            Launch::Program(program, _) => Ok(program),
            Launch::Managed { pin, bin_name, .. } => {
                match crate::adapter_install::installed_entry(&pin, bin_name) {
                    Some(entry) => Ok(entry),
                    None => crate::adapter_install::find_npm()
                        .ok_or_else(|| HarnessError::NotInstalled(self.spec.install_hint.into())),
                }
            }
            Launch::Archive { entry, .. } => Ok(entry),
        }
    }

    /// Resolve what to spawn: an explicit/installed adapter binary, or the
    /// managed install of the spec's pinned npm package. `NotInstalled` only
    /// when neither the binary nor the machinery to install it (npm) exists.
    fn find_server(&self) -> Option<PathBuf> {
        find_on_paths(self.spec.executable, (self.spec.extra_paths)()).or_else(|| {
            if self.spec.id == HarnessId::Antigravity {
                ["agy_acp_server.par", "agy_acp_server.exe"]
                    .into_iter()
                    .find_map(|name| find_on_paths(name, (self.spec.cli_extra_paths)()))
            } else {
                None
            }
        })
    }

    fn installed_archive_entry(&self) -> Option<PathBuf> {
        if self.spec.id == HarnessId::Antigravity {
            return newest_antigravity_install().map(|(_, entry)| entry);
        }
        crate::archive_install::installed_entry(self.spec.archive.as_ref()?)
    }

    /// Resolve what to spawn: an explicit/installed adapter binary, the
    /// managed install of the spec's pinned npm package, or an installed
    /// archive. Governed providers return the Company OS broker plus its
    /// provider/protocol arguments.
    fn resolve_launch(&self) -> Result<Launch, HarnessError> {
        if let Some(provider) = self.governed_provider {
            let provider_name = crate::runtime_policy::broker_provider_name(provider)
                .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
            let executable = self
                .executable
                .clone()
                .or_else(|| {
                    std::env::var_os(crate::runtime_policy::PROVIDER_BROKER_EXECUTABLE_ENV)
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                })
                .or_else(|| {
                    find_on_paths(
                        crate::runtime_policy::PROVIDER_BROKER_NAME,
                        Self::company_os_provider_broker_paths(),
                    )
                })
                .ok_or_else(|| {
                    HarnessError::NotInstalled(
                        "Company OS provider broker is not configured or installed; set "
                            .to_owned()
                            + crate::runtime_policy::PROVIDER_BROKER_EXECUTABLE_ENV,
                    )
                })?;
            if executable.file_name().and_then(|name| name.to_str())
                != Some(crate::runtime_policy::PROVIDER_BROKER_NAME)
            {
                return Err(HarnessError::NotInstalled(
                    "governed providers must launch through the Company OS provider broker"
                        .to_owned(),
                ));
            }
            return Ok(Launch::Program(
                executable,
                vec![
                    "--provider".into(),
                    provider_name.into(),
                    "--protocol".into(),
                    "acp".into(),
                ],
            ));
        }

        let spec_args: Vec<String> = self.spec.args.iter().map(|a| a.to_string()).collect();
        if let Some(p) = &self.executable {
            return crate::executable::validate_native_override(p)
                .map(|program| Launch::Program(program, spec_args));
        }
        if let Some(p) = std::env::var_os(self.spec.env_override)
            && !p.is_empty()
        {
            return crate::executable::validate_native_override(&PathBuf::from(p))
                .map(|program| Launch::Program(program, spec_args));
        }
        if let Some(found) = self.find_server() {
            return Ok(Launch::Program(found, spec_args));
        }
        if let Some(pkg) = self.spec.npm_package {
            let pin = crate::adapter_install::NpmPin::parse(pkg);
            if crate::adapter_install::installed_entry(&pin, self.spec.executable).is_some()
                || crate::adapter_install::find_npm().is_some()
            {
                return Ok(Launch::Managed {
                    pin,
                    bin_name: self.spec.executable,
                    args: spec_args,
                });
            }
        }
        if self.spec.archive.is_some() {
            let entry = self
                .installed_archive_entry()
                .ok_or_else(|| HarnessError::NotInstalled(self.spec.install_hint.into()))?;
            return Ok(Launch::Archive {
                entry,
                args: spec_args,
            });
        }
        Err(HarnessError::NotInstalled(self.spec.install_hint.into()))
    }

    fn company_os_provider_broker_paths() -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(root) = std::env::var_os("HSMII_HOME").map(PathBuf::from) {
            paths.push(
                root.join("scripts")
                    .join(crate::runtime_policy::PROVIDER_BROKER_NAME),
            );
        }
        if let Some(root) = PathBuf::from(env!("CARGO_MANIFEST_DIR")).ancestors().nth(4) {
            paths.push(
                root.join("scripts")
                    .join(crate::runtime_policy::PROVIDER_BROKER_NAME),
            );
        }
        paths
    }

    /// Validate the local Company OS binding before an ACP child starts. The
    /// child receives only the response-derived identity/scopes; bearer and
    /// principal tokens stay in this host-side request. If validation is not
    /// available, let the deny-all adapter start so it can render an
    /// answerable authorization panel instead of failing as an opaque spawn.
    ///
    /// A verified launch also resolves the company's governance-adopted chat
    /// model so the child runs on what policy adopted rather than whatever the
    /// launcher's env file says. Model resolution is intentionally fail-closed
    /// for an executing Company OS run: a missing or contradictory authority
    /// must not turn into an ambient local-provider fallback. Discovery still
    /// uses this optional projection because it does not execute a model turn.
    async fn company_authorization(&self) -> Option<CompanyOsLaunch> {
        // Company OS' production picker is brokered through the selected
        // provider. Retain this direct authorization seam only for an
        // explicitly constructed compatibility harness; it must never run
        // for the default Company OS picker or turn it into an ambient local
        // provider fallback.
        if self.spec.id != HarnessId::CompanyOs || self.governed_provider.is_some() {
            return None;
        }
        let binding = match CompanyOsBinding::from_environment() {
            Ok(binding) => binding,
            Err(error) => {
                tracing::debug!(target: "zeron_harness::acp", %error, "Company OS authorization material unavailable");
                return None;
            }
        };
        let authorization = match binding.verify().await {
            Ok(authorization) => authorization,
            Err(error) => {
                tracing::debug!(target: "zeron_harness::acp", %error, "Company OS authorization validation unavailable");
                return None;
            }
        };
        let governed_model = match binding.active_governed_model().await {
            Ok(model) => model,
            Err(error) => {
                tracing::debug!(target: "zeron_harness::acp", %error, "Company OS governed model unavailable; an executing run will refuse model authority");
                None
            }
        };
        Some(CompanyOsLaunch {
            authorization,
            governed_model,
        })
    }

    async fn admit_governed_runtime(
        &self,
        model: Option<&str>,
        workspace_root: &str,
        task_id: Option<&str>,
        request_allow_subagents: bool,
    ) -> Result<Option<GovernedRuntime>, HarnessError> {
        let Some(provider) = self.governed_provider else {
            return Ok(None);
        };
        let provider = crate::runtime_policy::broker_provider_name(provider)
            .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
        let broker_executable = self.launch_program()?;
        let (binding, device_issued_task_binding) = CompanyOsBinding::from_environment()
            .map_err(HarnessError::Protocol)?
            .for_task_runtime()
            .await
            .map_err(HarnessError::Protocol)?;
        let grant = binding
            .admit_provider_runtime_with_options(
                provider,
                model,
                workspace_root,
                task_id,
                request_allow_subagents,
            )
            .await
            .map_err(HarnessError::Protocol)?;
        let grant_file = match crate::run_grant_file::RunGrantFile::for_run(&grant, &binding) {
            Ok(file) => file,
            Err(error) => {
                if let Err(settlement) = binding
                    .settle_runtime_run(&grant, "error", Some(&error))
                    .await
                {
                    tracing::warn!(%settlement,"could not settle a run whose private authority file failed");
                }
                return Err(HarnessError::Protocol(error));
            }
        };
        Ok(Some(GovernedRuntime {
            binding,
            device_issued_task_binding,
            grant_file: Some(grant_file),
            renewal: None,
            renewal_retry_at: None,
            grant,
            broker_executable,
        }))
    }

    async fn spawn_run_agent(
        &self,
        cwd: Option<&str>,
        model: Option<&str>,
        task_id: Option<&str>,
        request_allow_subagents: bool,
    ) -> Result<(Child, crate::StderrTail, Option<GovernedRuntime>), HarnessError> {
        let canonical_model = if self.governed_provider.is_some() {
            let selected = crate::runtime_policy::canonical_governed_model(self.spec.id, model)
                .map_err(HarnessError::Protocol)?;
            Some(
                if self.spec.id == HarnessId::OpenRouter
                    && self.governed_provider == Some(HarnessId::Omp)
                {
                    canonical_openrouter_model_for_omp(&selected)
                } else {
                    selected
                },
            )
        } else {
            crate::runtime_policy::validate_model_selection(self.spec.id, model)
                .map_err(HarnessError::Protocol)?;
            model.map(|model| {
                if self.spec.id == HarnessId::Omp {
                    crate::runtime_policy::canonical_omp_model(model)
                } else {
                    model.trim().to_owned()
                }
            })
        };
        if let Some(selected) = canonical_model.as_deref()
            && self.governed_provider.is_some()
        {
            let catalog = self.models().await?;
            if !catalog.iter().any(|model| model.id == selected) {
                return Err(HarnessError::Protocol(format!(
                    "model `{selected}` is not in the governed catalog for {:?}",
                    self.spec.id
                )));
            }
        }
        if let (Some(provider), Some(model)) = (self.governed_provider, canonical_model.as_deref())
        {
            let provider = crate::runtime_policy::broker_provider_name(provider)
                .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
            let broker = self.launch_program()?;
            let readiness =
                crate::runtime_policy::probe_model_readiness(&broker, provider, model).await;
            if let Some(message) = crate::runtime_policy::unavailable_readiness_message(&readiness)
            {
                return Err(HarnessError::Protocol(format!(
                    "{message}; no governed provider turn, Company OS admission, or MCP call was started"
                )));
            }
        }
        let runtime = self
            .admit_governed_runtime(
                canonical_model.as_deref(),
                cwd.ok_or_else(|| {
                    HarnessError::Protocol(
                        "governed provider launch requires an exact workspace root".into(),
                    )
                })?,
                task_id,
                request_allow_subagents,
            )
            .await?;
        let company_launch = self.company_authorization().await;
        if self.spec.id == HarnessId::CompanyOs && self.governed_provider.is_none() {
            require_company_os_run_model(company_launch.as_ref())?;
        }
        let spawned = self.spawn_agent_with_context(
            cwd,
            company_launch.as_ref(),
            runtime.as_ref(),
            canonical_model.as_deref(),
        );
        match spawned {
            Ok((child, stderr_tail)) => Ok((child, stderr_tail, runtime)),
            Err(error) => {
                if let Some(runtime) = runtime.as_ref()
                    && let Err(settlement_error) = runtime
                        .binding
                        .settle_runtime_run(&runtime.grant, "error", Some(&error.to_string()))
                        .await
                {
                    return Err(HarnessError::Protocol(format!(
                        "{error}; Company OS could not settle the admitted run: {settlement_error}"
                    )));
                }
                Err(error)
            }
        }
    }

    /// Resolve to a concrete (program, args), running the managed install if
    /// it hasn't completed yet. `block_on_install: false` (discovery paths)
    /// never waits on npm: it kicks the install in the background and errors
    /// out, so a picker open falls back to the static catalog instead of
    /// stalling for however long a 500MB dependency tree takes to land.
    /// Resolve the server, optionally waiting for its managed installation.
    #[doc(hidden)]
    pub async fn resolve_program(
        &self,
        block_on_install: bool,
    ) -> Result<(PathBuf, Vec<String>), HarnessError> {
        match self.resolve_launch()? {
            Launch::Program(program, args) => Ok((program, args)),
            Launch::Managed {
                pin,
                bin_name,
                args,
            } => {
                let entry = match crate::adapter_install::installed_entry(&pin, bin_name) {
                    Some(entry) => entry,
                    None if block_on_install => {
                        crate::adapter_install::ensure_installed(
                            pin,
                            bin_name,
                            self.spec.display_name,
                        )
                        .await?
                    }
                    None => {
                        let display_name = self.spec.display_name;
                        tokio::spawn(async move {
                            if let Err(e) = crate::adapter_install::ensure_installed(
                                pin,
                                bin_name,
                                display_name,
                            )
                            .await
                            {
                                tracing::warn!(
                                    target: "zeron_harness::adapter_install",
                                    "background adapter install failed: {e}"
                                );
                            }
                        });
                        return Err(HarnessError::Protocol(format!(
                            "{} adapter is installing in the background",
                            self.spec.display_name
                        )));
                    }
                };
                let (program, mut node_args) = crate::adapter_install::launch_for_entry(&entry)?;
                node_args.extend(args);
                Ok((program, node_args))
            }
            Launch::Archive { entry, args } => Ok((entry, args)),
        }
    }

    /// The agent's own CLI running `args` (`grok login`, `hermes auth add`),
    /// resolved exactly as a launch resolves it — the env override, PATH, the
    /// login shell, install dirs, the managed npm install — minus the ACP
    /// server arguments. Only meaningful for agents whose server IS their CLI
    /// (Grok, Devin, Hermes); Pi's server is a separate adapter.
    pub async fn cli_command(&self, args: &[&str]) -> Result<Command, HarnessError> {
        let (exe, mut launch_args) = self.resolve_program(false).await?;
        let prefix = launch_args.len().saturating_sub(self.spec.args.len());
        launch_args.truncate(prefix);
        let mut cmd = Command::new(&exe);
        cmd.args(launch_args).args(args);
        crate::compose_child_path(&mut cmd, &exe);
        Ok(cmd)
    }

    fn configure_adapter_environment(&self, cmd: &mut Command, executable: &Path) {
        if self.spec.id == HarnessId::Antigravity
            && let Some(parent) = executable.parent()
        {
            let sibling = parent.join("localharness_external");
            if sibling.is_file() {
                cmd.env("ANTIGRAVITY_HARNESS_PATH", sibling);
                cmd.env("PYTHONUNBUFFERED", "1");
            }
        }
    }

    fn adapter_scratch(&self) -> Result<Option<ScratchDir>, HarnessError> {
        Ok(matches!(self.resolve_launch()?, Launch::Archive { .. })
            .then(|| ScratchDir::new(self.spec.executable))
            .transpose()?)
    }

    async fn spawn_agent(
        &self,
        cwd: Option<&str>,
        block_on_install: bool,
        extra_args: &[String],
        _mcp: Option<&zeron_proto::McpServer>,
    ) -> Result<
        (
            Option<ScratchDir>,
            Child,
            crate::StderrTail,
            CancellationToken,
        ),
        HarnessError,
    > {
        let (exe, args) = self.resolve_program(block_on_install).await?;
        let mut cmd = Command::new(&exe);
        cmd.args(args);
        cmd.args(extra_args);
        child::configure(&mut cmd);
        crate::compose_child_path(&mut cmd, &exe);
        self.configure_adapter_environment(&mut cmd, &exe);
        if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
            cmd.current_dir(cwd);
        }
        if self.spec.id == HarnessId::Antigravity {
            cmd.env("GEMINI_HOME", antigravity_paths::home()?);
            match noop_browser() {
                Ok(browser) => {
                    cmd.env("BROWSER", browser);
                }
                // an unsuppressed browser only matters if the server asks
                // for sign-in, which the prompt watchers then stop.
                Err(error) => {
                    tracing::warn!(%error, "Antigravity browser suppression is unavailable")
                }
            }
        }
        let scratch = self.adapter_scratch()?;
        if let Some(dir) = &scratch {
            dir.apply(&mut cmd);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                HarnessError::NotInstalled(crate::executable::binary_hint(&exe))
            } else {
                HarnessError::Io(e)
            }
        })?;
        let mut child = Child::new(child);
        let stderr_tail = crate::StderrTail::default();
        let sign_in_prompted = CancellationToken::new();
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            let prompted = sign_in_prompted.clone();
            let harness = self.spec.id;
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "zeron_harness::acp", "stderr: {line}");
                    tail.push(&line);
                    if is_sign_in_prompt(harness, &line) {
                        prompted.cancel();
                    }
                }
                tail.close();
            });
        }
        Ok((scratch, child, stderr_tail, sign_in_prompted))
    }

    /// Governed spawn: an ACP child whose environment is rebuilt from the
    /// server-owned Company OS grant only. The broker is a trust boundary —
    /// it never inherits the desktop's ambient credentials, and the Company
    /// OS authority handoff env vars are always scrubbed before launch.
    fn spawn_agent_with_context(
        &self,
        cwd: Option<&str>,
        company_launch: Option<&CompanyOsLaunch>,
        governed_runtime: Option<&GovernedRuntime>,
        model: Option<&str>,
    ) -> Result<(Child, crate::StderrTail), HarnessError> {
        let (exe, args) = match self.resolve_launch()? {
            Launch::Program(program, args) => (program, args),
            Launch::Archive { entry, args } => (entry, args),
            Launch::Managed { .. } => {
                return Err(HarnessError::Protocol(
                    "governed providers must launch through the Company OS provider broker".into(),
                ));
            }
        };
        let mut cmd = Command::new(&exe);
        cmd.args(args);
        if self.governed_provider.is_some() {
            let runtime = governed_runtime.ok_or_else(|| {
                HarnessError::Protocol(
                    "Company OS governed provider requires a runtime grant".into(),
                )
            })?;
            let grant = &runtime.grant;
            let expected_provider = self
                .governed_provider
                .and_then(crate::runtime_policy::broker_provider_name)
                .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
            if grant.provider != expected_provider {
                return Err(HarnessError::Protocol(
                    "Company OS runtime grant provider does not match the selected provider".into(),
                ));
            }
            grant
                .host_model_binding
                .validate(&grant.provider)
                .map_err(HarnessError::Protocol)?;
            if model
                .map(str::trim)
                .is_some_and(|selected| selected != grant.host_model_binding.effective_model)
            {
                return Err(HarnessError::Protocol(
                    "Company OS runtime model selection contradicts the admitted host model binding".into(),
                ));
            }
            // A broker is a trust boundary, not a child that inherits the
            // desktop's ambient credentials. Rebuild its environment from the
            // server-owned grant only.
            cmd.env_clear();
            for (name, value) in runtime_broker_environment(runtime)? {
                cmd.env(name, value);
            }
            cmd.env("HSM_COMPANY_DESKTOP_API_BASE", &runtime.binding.api_base);
        } else {
            crate::compose_child_path(&mut cmd, &exe);
        }
        if self.spec.id == HarnessId::CompanyOs {
            // Never inherit a caller-authored authority handoff. Only the
            // response of the host-side principal-session validation below
            // may populate these variables for the ACP child.
            cmd.env_remove("HSM_ACP_VERIFIED_COMPANY_ID")
                .env_remove("HSM_ACP_VERIFIED_PRINCIPAL")
                .env_remove("HSM_ACP_VERIFIED_SCOPES");
        }
        if let Some(launch) = company_launch {
            for (name, value) in company_os_environment(launch) {
                cmd.env(name, value);
            }
        }
        if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                HarnessError::NotInstalled(exe.display().to_string())
            } else {
                HarnessError::Io(e)
            }
        })?;
        let stderr_tail = crate::StderrTail::default();
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "zeron_harness::acp", "stderr: {line}");
                    tail.push(&line);
                }
            });
        }
        Ok((Child::new(child), stderr_tail))
    }

    /// Short-lived discovery run for [`Harness::commands`]: initialize, scan
    /// the response, then try one unauthenticated `session/new` and wait
    /// briefly for `available_commands_update`. Best-effort — an agent that
    /// refuses sessions before login still surfaces whatever the handshake
    /// advertised.
    async fn discover_commands(
        &self,
        cwd: Option<&std::path::Path>,
    ) -> Result<Vec<SlashCommand>, HarnessError> {
        let (_scratch, mut child, _stderr, sign_in_prompted) = self
            .spawn_agent(cwd.and_then(|p| p.to_str()), false, &[], None)
            .await?;
        let (client, mut incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => {
                client_with_sign_in_prompt(stdin, stdout, self.spec.id, &sign_in_prompted)
            }
            _ => {
                child.shutdown(self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let discovery = async {
            let init = client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            let mut commands = scan_available_commands(&init);
            {
                let cwd = cwd
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(crate::executable::home_or_current_dir);
                let session = client
                    .request("session/new", json!({ "cwd": cwd, "mcpServers": [] }))
                    .await;
                if session.is_ok() {
                    // The update usually arrives within milliseconds of the
                    // session response; 2s bounds a quiet agent.
                    let deadline = tokio::time::sleep(Duration::from_secs(2));
                    tokio::pin!(deadline);
                    loop {
                        tokio::select! {
                            inc = incoming.recv() => match inc {
                                Some(Incoming::Notification { method, params })
                                    if method == "session/update" =>
                                {
                                    let update = params.get("update").cloned().unwrap_or(Value::Null);
                                    if update.get("sessionUpdate").and_then(Value::as_str)
                                        == Some("available_commands_update")
                                    {
                                        commands = parse_commands(update.get("availableCommands"));
                                        break;
                                    }
                                }
                                Some(Incoming::Request { id, .. }) => {
                                    client.respond_error(&id, -32601, "unsupported during discovery");
                                }
                                Some(_) => {}
                                None => break,
                            },
                            _ = &mut deadline => break,
                        }
                    }
                }
            }
            Ok::<Vec<SlashCommand>, HarnessError>(commands)
        };
        let discovery =
            unless_sign_in_prompted(discovery, &sign_in_prompted, self.spec.display_name);
        let result = tokio::time::timeout(self.model_discovery_timeout, discovery).await;
        child.shutdown(self.kill_grace).await;
        match result {
            Ok(inner) => inner,
            Err(_) => Err(HarnessError::Protocol("command discovery timed out".into())),
        }
    }

    /// One short-lived probe for the agent's real model list: initialize →
    /// `session/new`, then read the response's first-class `models`
    /// (SessionModelState) with the `model` config option as fallback. The
    /// wire is the source of truth — the spec's static catalog only enriches
    /// matching entries and names the pick when the agent advertises nothing.
    async fn discover_models(&self) -> Result<Vec<Model>, HarnessError> {
        let (_scratch, mut child, stderr_tail, sign_in_prompted) =
            self.spawn_agent(None, false, &[], None).await?;
        let (client, _incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => {
                client_with_sign_in_prompt(stdin, stdout, self.spec.id, &sign_in_prompted)
            }
            _ => {
                child.shutdown(self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let discovery = async {
            client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            let cwd = crate::executable::home_or_current_dir();
            let session = client
                .request("session/new", json!({ "cwd": cwd, "mcpServers": [] }))
                .await?;
            let mut models = models_from_session(&session, &(self.spec.models)());
            // Cursor: parameterized picker (base ids + optimize_for / effort /
            // fast) when the client opts in; exploded-variant fallback otherwise.
            if self.spec.id == HarnessId::Cursor {
                models = cursor::enrich_models(models, &session);
            }
            // Prompt-convention modes (Claude Ultrathink) extend any real
            // ladder — never an effort-less model's empty one.
            for model in &mut models {
                if !model.reasoning_levels.is_empty() {
                    for extra in self.spec.ladder_extras {
                        if !model.reasoning_levels.contains(extra) {
                            model.reasoning_levels.push(*extra);
                        }
                    }
                }
            }
            if self.spec.effort_in_model_id {
                models = group_effort_variants(models);
            }
            Ok::<Vec<Model>, HarnessError>(models)
        };
        let discovery =
            unless_sign_in_prompted(discovery, &sign_in_prompted, self.spec.display_name);
        let result = tokio::time::timeout(self.model_discovery_timeout, discovery).await;
        child.shutdown(self.kill_grace).await;
        match result {
            Ok(inner) => inner,
            Err(_) => {
                let mut error = format!(
                    "{} model discovery did not complete within {}s",
                    self.spec.display_name,
                    self.model_discovery_timeout.as_secs()
                );
                if let Some(stderr) = stderr_tail.snapshot() {
                    error.push_str("; stderr: ");
                    error.push_str(&stderr);
                }
                Err(HarnessError::Protocol(error))
            }
        }
    }
}

/// Map an advertised `thought_level` value id onto zeron's ladder.
fn reasoning_from_value(value: &str) -> Option<ReasoningLevel> {
    match norm_id(value).as_str() {
        "minimal" => Some(ReasoningLevel::Minimal),
        "low" => Some(ReasoningLevel::Low),
        "medium" => Some(ReasoningLevel::Medium),
        "high" => Some(ReasoningLevel::High),
        "xhigh" => Some(ReasoningLevel::XHigh),
        "max" => Some(ReasoningLevel::Max),
        "ultra" => Some(ReasoningLevel::Ultra),
        "ultracode" => Some(ReasoningLevel::Ultracode),
        "ultrathink" => Some(ReasoningLevel::Ultrathink),
        _ => None,
    }
}

/// Derive the model list a `session/new` response advertises. The `model`
/// config option's choices come FIRST, the legacy first-class `models` state
/// is only a fallback: the org adapters enumerate one `availableModels` entry
/// per model × effort combination on that deprecated surface (Zed dropped it
/// entirely), while their `configOptions` carry base model ids with effort as
/// a separate `thought_level` option. `[1m]`-suffixed long-context variants
/// collapse into the base model's Context Window trait, matching the static
/// catalogs. Traits come off the wire too — every select/boolean config
/// option outside mode/model/thought_level becomes a `ModelOption` — so
/// unmatched models keep fast mode etc.; the catalog only enriches matched
/// ids with label/description/per-model ladders.
fn models_from_session(session_response: &Value, catalog: &[Model]) -> Vec<Model> {
    let config_options = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default();

    let ladder: Vec<ReasoningLevel> = config_options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("thought_level"))
        .and_then(|o| o.get("options").and_then(Value::as_array))
        .map(|opts| {
            opts.iter()
                .filter_map(|o| o.get("value").and_then(Value::as_str))
                .filter_map(reasoning_from_value)
                .collect()
        })
        .unwrap_or_default();
    let wire_options: Vec<ModelOption> = config_options
        .iter()
        .filter_map(trait_from_config_option)
        .collect();

    let exact = |id: &str| catalog.iter().find(|m| norm_id(&m.id) == norm_id(id));
    // Family-alias catalog row: the claude adapter advertises bare aliases
    // (`opus`, `sonnet`, `haiku`) meaning "the current generation" — match
    // them to the first (flagship-ordered) catalog row of that family so
    // the picker shows the curated label/ladder ("Opus 5.5") instead of the
    // terse alias. Alphabetic-only ids ONLY: versioned ids
    // (`gpt-5.2-codex`) must never fuzzy-match a foreign row.
    let alias = |id: &str| {
        let norm = norm_id(id);
        (!norm.is_empty() && norm.chars().all(|c| c.is_ascii_alphabetic()))
            .then(|| catalog.iter().find(|m| norm_id(&m.id).contains(&norm)))
            .flatten()
    };
    let build = |id: &str,
                 name: Option<&str>,
                 description: Option<&str>,
                 options: Vec<ModelOption>|
     -> Model {
        let exact = exact(id);
        let aliased = if exact.is_none() { alias(id) } else { None };
        let known = exact.or(aliased);
        // The wire name wins for real ids; an ALIAS row's terse wire name
        // ("Opus") loses to the curated family label/description.
        Model {
            id: id.to_owned(),
            label: aliased
                .map(|m| m.label.clone())
                .or_else(|| name.map(str::to_owned))
                .or_else(|| known.map(|m| m.label.clone()))
                .unwrap_or_else(|| id.to_owned()),
            description: aliased
                .and_then(|m| m.description.clone())
                .or_else(|| description.map(str::to_owned))
                .or_else(|| known.and_then(|m| m.description.clone())),
            reasoning_levels: match known.filter(|m| !m.reasoning_levels.is_empty()) {
                Some(m) => m.reasoning_levels.clone(),
                None => ladder.clone(),
            },
            options,
            readiness: Default::default(),
        }
    };

    let model_select: Vec<&Value> = config_options
        .iter()
        .find(|o| o.get("category").and_then(Value::as_str) == Some("model"))
        .and_then(|o| o.get("options").and_then(Value::as_array))
        .map(|opts| opts.iter().collect())
        .unwrap_or_default();
    if !model_select.is_empty() {
        let raw_ids: Vec<&str> = model_select
            .iter()
            .filter_map(|o| o.get("value").and_then(Value::as_str))
            .collect();
        // `default` is an ALIAS row (Claude Code's "Default (recommended)"),
        // duplicating whichever real model the CLI resolves it to — dropped
        // whenever a real row exists (it read as clutter in the picker, user
        // request). Send-side, a chat that saved `default` still matches the
        // advertised value exactly.
        let has_real = raw_ids.iter().any(|id| norm_id(id) != "default");
        return model_select
            .iter()
            .filter_map(|o| {
                let id = o.get("value").and_then(Value::as_str)?;
                if has_real && norm_id(id) == "default" {
                    return None;
                }
                let name = o.get("name").and_then(Value::as_str);
                let description = o.get("description").and_then(Value::as_str);
                let mut options = wire_options.clone();
                if let Some(base) = strip_context_hint(id) {
                    // A 1M variant with its bare base advertised too folds
                    // into THAT row's Context Window trait (added below).
                    if raw_ids.contains(&base) {
                        return None;
                    }
                    // Orphan 1M variant (`opus[1m]` with no bare `opus` —
                    // the CLI pins the 1M window): present it AS the base
                    // model with the trait defaulting to 1M, instead of a
                    // one-off "Opus (1M context)" row (user request). The
                    // send path recomposes the advertised id via
                    // `pick_model_value`'s compose/family fallback.
                    let mut window = crate::claude::catalog::context_window();
                    window.default_choice = "1m".into();
                    options.push(window);
                    return Some(build(
                        base,
                        name.map(strip_trailing_parenthetical)
                            .filter(|n| !n.is_empty()),
                        description,
                        options,
                    ));
                }
                if raw_ids
                    .iter()
                    .any(|raw| strip_context_hint(raw) == Some(id))
                {
                    options.push(crate::claude::catalog::context_window());
                }
                Some(build(id, name, description, options))
            })
            .collect();
    }

    // Legacy fallback for agents predating session config options. The
    // catalog's own option sets apply here — nothing arrives on the wire.
    session_response
        .get("models")
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            let id = m.get("modelId").and_then(Value::as_str)?;
            Some(build(
                id,
                m.get("name").and_then(Value::as_str),
                m.get("description").and_then(Value::as_str),
                exact(id).map(|k| k.options.clone()).unwrap_or_default(),
            ))
        })
        .collect()
}

/// A session config option surfaced as a Traits-dropdown section. Mode is
/// zeron's own (forced to the no-prompts choice), model rides the model rows,
/// and thought_level is the Reasoning ladder — everything else the agent
/// advertises (fast mode, collaboration mode, agent persona, …) passes
/// through. `currentValue` doubles as the default: it is the state the
/// session opens in. Booleans render as an off/on select, mirroring the
/// catalogs (zeron never declares the boolean config capability, so adapters
/// send selects, but handle the shape defensively).
fn trait_from_config_option(option: &Value) -> Option<ModelOption> {
    if matches!(
        option.get("category").and_then(Value::as_str),
        Some("mode" | "model" | "thought_level")
    ) {
        return None;
    }
    let id = option.get("id").and_then(Value::as_str)?;
    let label = option.get("name").and_then(Value::as_str).unwrap_or(id);
    match option.get("type").and_then(Value::as_str)? {
        "select" => {
            let choices: Vec<ModelOptionChoice> = option
                .get("options")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(|c| {
                    let id = c.get("value").and_then(Value::as_str)?;
                    Some(ModelOptionChoice {
                        id: id.to_owned(),
                        label: c
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_owned(),
                    })
                })
                .collect();
            let default_choice = option
                .get("currentValue")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| choices.first().map(|c| c.id.clone()))?;
            (choices.len() > 1).then(|| ModelOption {
                id: id.to_owned(),
                label: label.to_owned(),
                choices,
                default_choice,
            })
        }
        "boolean" => Some(ModelOption {
            id: id.to_owned(),
            label: label.to_owned(),
            choices: vec![
                ModelOptionChoice {
                    id: "off".into(),
                    label: "Off".into(),
                },
                ModelOptionChoice {
                    id: "on".into(),
                    label: "On".into(),
                },
            ],
            default_choice: if option.get("currentValue") == Some(&Value::Bool(true)) {
                "on".into()
            } else {
                "off".into()
            },
        }),
        _ => None,
    }
}

#[async_trait]
impl Harness for AcpHarness {
    fn id(&self) -> HarnessId {
        self.spec.id
    }
    fn display_name(&self) -> &str {
        self.spec.display_name
    }
    fn execution_lane(&self) -> HarnessExecutionLane {
        if self.spec.id == HarnessId::CompanyOs || self.governed_provider.is_some() {
            HarnessExecutionLane::CompanyOsBroker
        } else {
            HarnessExecutionLane::LocalDevelopment
        }
    }
    fn authoritative_prompt_end(&self) -> bool {
        // ACP session/prompt owns the turn until its response. The engine's
        // quiet watchdog must not park a still-pending model request either.
        true
    }
    /// `session/cancel` settles the prompt `cancelled`; the agent process
    /// and its session take the next `session/prompt`.
    fn stops_turn_in_place(&self) -> bool {
        true
    }
    /// The session's model, effort and model options are selected over the
    /// protocol (`session/set_model`, `session/set_config_option`), so a
    /// change applies between turns without a new agent. Clearing one back
    /// to the agent's default cannot be expressed that way.
    fn reconfigures_in_place(&self, live: &RunRequest, next: &RunRequest) -> bool {
        live.cwd == next.cwd
            && (next.model.is_some() || live.model.is_none())
            && (next.reasoning.is_some() || live.reasoning.is_none())
            && live
                .model_options
                .keys()
                .all(|key| next.model_options.contains_key(key))
    }

    fn supports_steering(&self) -> bool {
        self.spec.id != HarnessId::CompanyOs && self.governed_provider.is_none()
    }
    fn steering_mode(&self) -> SteeringMode {
        self.spec.steering_mode
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        self.spec.reasoning_levels
    }

    /// The agent's own CLI, not the adapter: `claude` counts as installed even
    /// when `claude-agent-acp` would arrive via npx, and an npx-reachable
    /// adapter does NOT count when the CLI itself is missing. Explicit
    /// executables (tests, `*_EXECUTABLE` overrides) always count.
    fn installed(&self) -> bool {
        if self.governed_provider.is_some() {
            return self.resolve_launch().is_ok();
        }
        // Overrides go through the same validation as `resolve_launch`, so an
        // override that points at nothing reports not-installed instead of an
        // agent that shows up in the composer and then fails to launch.
        if let Some(p) = &self.executable {
            return crate::executable::validate_native_override(p).is_ok();
        }
        if let Some(p) = std::env::var_os(self.spec.env_override)
            && !p.is_empty()
        {
            return crate::executable::validate_native_override(&PathBuf::from(p)).is_ok();
        }
        if self.installed_archive_entry().is_some() {
            return true;
        }
        if self.spec.id == HarnessId::Antigravity {
            self.find_server().is_some()
        } else {
            find_on_paths(self.spec.cli_executable, (self.spec.cli_extra_paths)()).is_some()
        }
    }

    fn executable_path(&self) -> Option<PathBuf> {
        if self.spec.id == HarnessId::Antigravity {
            return match self.resolve_launch().ok()? {
                Launch::Program(program, _) => Some(program),
                Launch::Archive { entry, .. } => Some(entry),
                Launch::Managed { .. } => None,
            };
        }
        // Version checks and updates target the agent CLI when its transport differs.
        if self.spec.executable == self.spec.cli_executable {
            if let Some(path) = &self.executable {
                return Some(path.clone());
            }
            if let Some(path) = std::env::var_os(self.spec.env_override).filter(|p| !p.is_empty()) {
                return Some(PathBuf::from(path));
            }
        }
        find_on_paths(self.spec.cli_executable, (self.spec.cli_extra_paths)())
    }

    /// Devin refreshes through its native catalog command on each request.
    /// Other ACP agents use a fresh session probe, with the spec's static
    /// catalog as fallback when they advertise nothing or probing fails.
    fn model_context(&self) -> Result<Option<crate::ModelContext>, HarnessError> {
        let binary = match self.resolve_launch()? {
            Launch::Program(path, _) => path,
            Launch::Managed { pin, bin_name, .. } => {
                crate::adapter_install::installed_entry(&pin, bin_name)
                    .unwrap_or_else(|| PathBuf::from(format!("{}@{}", pin.name, pin.version)))
            }
            Launch::Archive { entry, .. } => entry,
        };
        let extra = if self.id() == HarnessId::Antigravity {
            let root = antigravity_paths::home()?.join("antigravity-acp");
            vec![
                root.join("settings.json"),
                root.join("oauth_creds.json"),
                root.join("google_accounts.json"),
                root.join("credentials.json"),
                root.join("auth.json"),
            ]
        } else {
            vec![]
        };
        crate::model_context::context(self.id(), &binary, &extra).map(Some)
    }
    fn fallback_models(&self) -> Vec<Model> {
        (self.spec.models)()
    }
    async fn model_catalog(&self, force: bool) -> Result<crate::ModelCatalog, HarnessError> {
        // Provider discovery is not a governed run. Do not mint a durable
        // Company OS agent_run merely to populate a picker; the broker's
        // runtime grant is created only by `run` below.
        if let Some(provider) = self.governed_provider {
            let launch = match self.resolve_launch()? {
                Launch::Program(program, _) | Launch::Archive { entry: program, .. } => program,
                Launch::Managed { .. } => {
                    return Err(HarnessError::Protocol(
                        "governed providers must launch through the Company OS provider broker"
                            .into(),
                    ));
                }
            };
            let models = if !matches!(
                self.spec.id,
                HarnessId::OpenRouter | HarnessId::Pi | HarnessId::Omp | HarnessId::CompanyOs
            ) {
                crate::governed_catalog::governed_static_catalog((self.spec.models)())
            } else {
                // Governed free-model discovery, cached like the native
                // catalog but never erroring: on discovery failure the
                // durable free-model router is retained.
                self.models_cache
                    .get_with_timeout(
                        force,
                        self.model_discovery_timeout * 3 + Duration::from_secs(1),
                        || self.model_context().map(|c| c.unwrap().key()),
                        || async {
                            let discovered =
                                crate::compatible::discover_openrouter_free_models().await;
                            let models = match discovered {
                                Ok(discovered) => {
                                    if self.spec.id == HarnessId::OpenRouter
                                        && provider == HarnessId::Omp
                                    {
                                        crate::governed_catalog::openrouter_via_omp_catalog(
                                            discovered,
                                        )
                                    } else {
                                        governed_catalog(self.spec.id, discovered)
                                    }
                                }
                                Err(error) => {
                                    tracing::debug!(
                                        target: "zeron_harness::acp",
                                        %error,
                                        "governed OpenRouter free-model discovery unavailable; retaining the durable free-model router"
                                    );
                                    if self.spec.id == HarnessId::OpenRouter
                                        && provider == HarnessId::Omp
                                    {
                                        crate::governed_catalog::openrouter_via_omp_catalog(
                                            Vec::new(),
                                        )
                                    } else {
                                        governed_catalog(self.spec.id, Vec::new())
                                    }
                                }
                            };
                            Ok(models)
                        },
                    )
                    .await
                    .map(|catalog| catalog.models)
                    .unwrap_or_else(|_| {
                        if self.spec.id == HarnessId::OpenRouter
                            && provider == HarnessId::Omp
                        {
                            crate::governed_catalog::openrouter_via_omp_catalog(Vec::new())
                        } else {
                            governed_catalog(self.spec.id, Vec::new())
                        }
                    })
            };
            let provider = crate::runtime_policy::broker_provider_name(provider)
                .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
            let provider_readiness =
                crate::runtime_policy::decorate_model_readiness(&launch, provider, models);
            let company_context = async {
                let binding = CompanyOsBinding::from_environment()?
                    .ensure_current()
                    .await?;
                binding.verified_company_context().await
            };
            let (models, company_context) = tokio::join!(provider_readiness, company_context);
            if let Ok((authorization, _)) = &company_context {
                let binding =
                    CompanyOsBinding::from_environment().map_err(HarnessError::Protocol)?;
                binding
                    .check_provider_runtime_policy(provider, &authorization.role)
                    .await
                    .map_err(HarnessError::Protocol)?;
            }
            return Ok(crate::ModelCatalog {
                models: decorate_company_tenant_context(models, company_context),
                source: "live",
            });
        }
        self.model_context()?.unwrap().log();
        self.models_cache
            .get_with_timeout(
                force,
                self.model_discovery_timeout * 3 + Duration::from_secs(1),
                || self.model_context().map(|c| c.unwrap().key()),
                || async {
                    if self.id() == HarnessId::Devin {
                        let (exe, _) = self.resolve_program(false).await?;
                        self.devin_models
                            .refresh(&exe, self.model_discovery_timeout)
                            .await
                    } else {
                        self.discover_models().await
                    }
                },
            )
            .await
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        // The picker and admission use the same catalog. A failed policy or
        // tenant check must never fall back to unrestricted static rows.
        if self.governed_provider.is_some() {
            return self
                .model_catalog(false)
                .await
                .map(|catalog| catalog.models);
        }
        self.resolve_launch()?;
        match self.model_catalog(true).await {
            Ok(catalog) => Ok(catalog.models),
            Err(error)
                if self.id() == HarnessId::Devin
                    || !crate::CatalogFailure::classify(&error).allows_stale() =>
            {
                Err(error)
            }
            Err(error) => {
                tracing::warn!(%error, source = "static", "Model discovery failed");
                Ok(self.fallback_models())
            }
        }
    }

    async fn skills(
        &self,
        cwd: &std::path::Path,
    ) -> Result<Option<Vec<zeron_proto::invocation::Skill>>, HarnessError> {
        let (mut skills, commands) = tokio::try_join!(
            crate::skills::discover(self.id(), cwd),
            self.workspace_commands
                .get(cwd, self.discover_commands(Some(cwd))),
        )?;
        crate::skills::attach_advertised_commands(self.id(), &mut skills, &commands);
        Ok(Some(skills))
    }

    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        if self.governed_provider.is_some() {
            self.resolve_launch()?;
            // Slash-command discovery is likewise advisory and must not
            // create a server-owned run outside an actual user turn.
            return Ok(Vec::new());
        }
        let discovered = self
            .commands
            .get_or_try_init(|| self.discover_commands(None))
            .await
            .cloned();
        let skills = skill_commands(&(self.spec.skill_dirs)());
        let mut commands = match discovered {
            Ok(commands) => commands,
            Err(_) if !skills.is_empty() => Vec::new(),
            Err(error) => return Err(error),
        };
        commands.retain(|command| !self.spec.hidden_commands.contains(&command.name.as_str()));
        for skill in skills {
            if !commands.iter().any(|command| command.name == skill.name) {
                commands.push(skill);
            }
        }
        Ok(commands)
    }

    async fn commands_for(&self, cwd: &std::path::Path) -> Result<Vec<SlashCommand>, HarnessError> {
        let discovered = self
            .workspace_commands
            .get(cwd, self.discover_commands(Some(cwd)))
            .await;
        let skills = skill_commands(&(self.spec.skill_dirs)());
        let mut commands = match discovered {
            Ok(commands) => commands,
            Err(_) if !skills.is_empty() => Vec::new(),
            Err(error) => return Err(error),
        };
        commands.retain(|command| !self.spec.hidden_commands.contains(&command.name.as_str()));
        for skill in skills {
            if !commands.iter().any(|command| command.name == skill.name) {
                commands.push(skill);
            }
        }
        Ok(commands)
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let mut request = request;
        if let Some(model) =
            crate::runtime_policy::migrate_legacy_model(self.spec.id, request.model.as_deref())
        {
            request.model = Some(model);
        }
        let company_os_task_id = request
            .model_options
            .get("company_os_task_id")
            .and_then(serde_json::Value::as_str);
        let request_allow_subagents = request
            .model_options
            .get("company_os_allow_subagents")
            .and_then(|value| {
                value.as_bool().or_else(|| {
                    value
                        .as_str()
                        .map(|choice| matches!(choice, "on" | "true" | "enabled"))
                })
            })
            .unwrap_or(false);
        let (scratch, mut child, stderr_tail, governed_runtime, sign_in_prompted) =
            if self.governed_provider.is_some() {
                let (child, stderr_tail, governed_runtime) = self
                    .spawn_run_agent(
                        Some(&request.cwd),
                        request.model.as_deref(),
                        company_os_task_id,
                        request_allow_subagents,
                    )
                    .await?;
                (
                    None,
                    child,
                    stderr_tail,
                    governed_runtime,
                    CancellationToken::new(),
                )
            } else {
                let (scratch, child, stderr_tail, sign_in_prompted) = self
                    .spawn_agent(Some(&request.cwd), true, &[], request.mcp.as_ref())
                    .await?;
                (scratch, child, stderr_tail, None, sign_in_prompted)
            };
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Protocol("agent child has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Protocol("agent child has no stdout".into()))?;
        let (client, incoming) =
            client_with_sign_in_prompt(stdin, stdout, self.spec.id, &sign_in_prompted);
        let (event_tx, event_rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(256);
        let devin_catalog = if self.spec.id == HarnessId::Devin {
            let (exe, _) = self.resolve_program(false).await?;
            Some(DevinCatalog {
                catalog: self.devin_models.clone(),
                exe,
                timeout: self.model_discovery_timeout,
            })
        } else {
            None
        };
        let devin_selection = match (request.model.as_deref(), &devin_catalog) {
            (Some(model), Some(devin)) => {
                let selection = devin.selection(model, &request.model_options).await;
                if selection.is_none() && model == devin_models::FUSION {
                    let chosen = |key: &str| {
                        request
                            .model_options
                            .get(key)
                            .and_then(Value::as_str)
                            .unwrap_or("default")
                            .to_owned()
                    };
                    return Err(HarnessError::Protocol(format!(
                        "Devin Fusion does not offer lead {} with sidekick {}; pick another sidekick",
                        chosen("lead"),
                        chosen("sidekick")
                    )));
                }
                selection
            }
            _ => None,
        };
        tokio::spawn(run_session(Session {
            child,
            scratch,
            client,
            incoming,
            event_tx,
            controls,
            request,
            harness: self.spec.id,
            agent_name: self.spec.display_name,
            prompt_transform: self.spec.prompt_transform,
            effort_values: self.spec.effort_values,
            prompt_complete_extension: self.spec.prompt_complete_extension,
            preempt_steers: self.spec.steering_mode == SteeringMode::StepBoundary,
            devin_selection,
            devin_catalog,
            resend_unstarted: self.spec.drops_unstarted_cancelled_prompt,
            prompt_stall: self.spec.prompt_stall,
            stall_hint: self.spec.stall_hint,
            effort_in_model_id: self.spec.effort_in_model_id,
            auth_method: self.spec.auth_method,
            sessions_root: self.sessions_root.clone(),
            interrupt_grace: self.interrupt_grace,
            kill_grace: self.kill_grace,
            handshake_timeout: self.handshake_timeout,
            stderr_tail,
            governed_runtime,
            sign_in_prompted,
        }));

        let events = futures::stream::unfold(event_rx, |mut rx| async move {
            rx.recv().await.map(|ev| (ev, rx))
        })
        .boxed();
        Ok(if self.spec.id == HarnessId::Antigravity {
            system_message::strip_system_message_echoes(events)
        } else {
            events
        })
    }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

struct Session {
    child: Child,
    scratch: Option<ScratchDir>,
    client: RpcClient,
    incoming: mpsc::Receiver<Incoming>,
    event_tx: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    controls: RunControls,
    request: RunRequest,
    harness: HarnessId,
    agent_name: &'static str,
    prompt_complete_extension: bool,
    /// Steers preempt the generation (descriptor: mid-turn steering).
    preempt_steers: bool,
    /// Devin: the requested model's catalog group (see `devin_models`).
    devin_selection: Option<devin_models::Selection>,
    /// Devin: the catalog a later model switch selects its group from.
    devin_catalog: Option<DevinCatalog>,
    /// See `AcpAgentSpec::drops_unstarted_cancelled_prompt`.
    resend_unstarted: bool,
    prompt_stall: Option<Duration>,
    stall_hint: &'static str,
    effort_in_model_id: bool,
    auth_method: Option<&'static str>,
    /// Sessions-root override for the subagent transcript tail (tests).
    sessions_root: Option<PathBuf>,
    prompt_transform: fn(Option<ReasoningLevel>, &str) -> String,
    effort_values: fn(Option<ReasoningLevel>, Option<&str>) -> Vec<&'static str>,
    interrupt_grace: Duration,
    kill_grace: Duration,
    handshake_timeout: Duration,
    stderr_tail: crate::StderrTail,
    governed_runtime: Option<GovernedRuntime>,
    sign_in_prompted: CancellationToken,
}

/// Devin's model catalog, for selecting a model's group on the live session.
struct DevinCatalog {
    catalog: std::sync::Arc<devin_models::Catalog>,
    exe: PathBuf,
    timeout: Duration,
}

impl DevinCatalog {
    async fn selection(
        &self,
        model: &str,
        options: &serde_json::Map<String, Value>,
    ) -> Option<devin_models::Selection> {
        self.catalog
            .selection(&self.exe, self.timeout, model, options)
            .await
    }
}

/// How a session selects a run's model, effort and model options.
#[derive(Clone, Copy)]
struct ConfigRules {
    harness: HarnessId,
    /// Company OS granted this run one exact model: a refusal ends it.
    governed: bool,
    effort_in_model_id: bool,
    effort_values: fn(Option<ReasoningLevel>, Option<&str>) -> Vec<&'static str>,
}

fn initialize_params(harness: HarnessId) -> Value {
    let mut capabilities = json!({
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
    });
    if harness == HarnessId::Devin {
        // Devin otherwise exposes only the parent's run_subagent call. This
        // unlocks lifecycle tags plus every nested message, thought, and tool
        // update, all of which DevinTracker can route. Do not advertise the
        // separate subagentControl extension: Zeron has no matching UI yet.
        capabilities["_meta"] = json!({ "cognition.ai/subagentSupport": true });
    }
    // Cursor's ACP server exposes Auto's Optimize For (and other model
    // parameters) when the client opts into parameterizedModelPicker;
    // without it the catalog uses exploded variant ids.
    if harness == HarnessId::Cursor {
        capabilities["_meta"] = json!({ "parameterizedModelPicker": true });
    }
    let (name, title) = if harness == HarnessId::CompanyOs {
        ("company-os-desktop", "Company OS")
    } else {
        ("zeron", "Zeron")
    };
    json!({
        "protocolVersion": 1,
        "clientInfo": {
            "name": name,
            "title": title,
            "version": env!("CARGO_PKG_VERSION"),
        },
        // Declined: agents fall back to their own fs/terminal access, which
        // is what zeron wants — the working tree is the source of truth for
        // the diff pane, and commands belong to the agent's own sandbox.
        "clientCapabilities": capabilities,
    })
}

/// `session/new` `mcpServers` for an injected server: ACP spells a stdio
/// server as name/command/args plus `[{name, value}]` env pairs. Empty when
/// the host injected nothing — the user's own servers come from the agent's
/// config, never from here.
fn acp_mcp_servers(mcp: Option<&zeron_proto::McpServer>) -> Vec<Value> {
    mcp.into_iter()
        .map(|mcp| {
            json!({
                "name": mcp.name,
                "command": mcp.command,
                "args": mcp.args,
                "env": mcp
                    .env
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// `initialize._meta.steering.supported` — the `_session/steering` extension
/// both org-maintained adapters advertise (not part of the v1 spec).
fn steering_supported(init: &Value) -> bool {
    init.get("_meta")
        .and_then(|m| m.get("steering"))
        .and_then(|s| s.get("supported"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Depth-limited scan for an `availableCommands` array anywhere in a response
/// (agents differ on where the handshake advertises them: top level, inside
/// `agentCapabilities`, or `_meta`).
fn scan_available_commands(value: &Value) -> Vec<SlashCommand> {
    fn scan(value: &Value, depth: u8) -> Option<&Value> {
        if depth == 0 {
            return None;
        }
        let obj = value.as_object()?;
        if let Some(cmds) = obj.get("availableCommands").filter(|c| c.is_array()) {
            return Some(cmds);
        }
        obj.values().find_map(|v| scan(v, depth - 1))
    }
    parse_commands(scan(value, 4))
}

fn new_message_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Rotate the assistant message id; returns (previous, next).
fn rotate(id: &mut String) -> (String, String) {
    let prev = std::mem::replace(id, new_message_id());
    (prev, id.clone())
}

async fn send(tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>, ev: AgentEvent) -> bool {
    tx.send(Ok(ev)).await.is_ok()
}

/// Normalize an option/model-option id for matching across naming styles
/// (`fastMode` == `fast_mode` == `fast-mode`).
fn norm_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Whether a model id carries the 1M-context hint, in either spelling: the
/// display form `opus[1m]` or the SDK-id form `claude-opus-4-6-1m`.
fn context_hint_1m(id: &str) -> bool {
    id.contains("[1m]") || id.ends_with("-1m")
}

/// The id with a trailing long-context hint removed; `None` when it carries
/// none.
fn strip_context_hint(id: &str) -> Option<&str> {
    id.strip_suffix("[1m]").or_else(|| id.strip_suffix("-1m"))
}

/// A wire display name with its trailing parenthetical removed
/// ("Opus (1M context)" → "Opus") — a folded base row must not keep the
/// variant tag.
fn strip_trailing_parenthetical(name: &str) -> &str {
    match name.rfind(" (") {
        Some(at) if name.ends_with(')') => name[..at].trim_end(),
        _ => name,
    }
}

/// Pick the advertised model value for a requested model id. Agents differ in
/// what they advertise: full ids (`claude-opus-5`), SDK aliases
/// (`opus`, `sonnet`, `haiku` — the claude adapter), and long-context
/// variants in either hint spelling. Exact match first (with the 1M compose
/// when the run selects the 1M window), then a family-token fallback that
/// prefers a variant matching the requested context window.
fn pick_model_value(requested: &str, available: &[&str], context_1m: bool) -> Option<String> {
    if context_1m {
        for composed in [format!("{requested}[1m]"), format!("{requested}-1m")] {
            if available.contains(&composed.as_str()) {
                return Some(composed);
            }
        }
    }
    if available.contains(&requested) {
        return Some(requested.to_owned());
    }
    // Family fallback: "claude-opus-5" → "opus" matches "opus[1m]".
    let family = ["fable", "opus", "sonnet", "haiku", "gpt"]
        .into_iter()
        .find(|f| norm_id(requested).contains(f))?;
    let candidates: Vec<&&str> = available
        .iter()
        .filter(|v| norm_id(v).contains(family))
        .collect();
    candidates
        .iter()
        .find(|v| context_hint_1m(v) == context_1m)
        .or_else(|| candidates.first())
        .map(|v| (**v).to_owned())
}

/// Pick a first-class ACP model switch when the session uses the legacy
/// `models` state instead of a category=model config option. Grok Build 1.0.5
/// has exactly this shape and accepts the selected id through
/// `session/set_model`; treating its advertised models as config options makes
/// the picker look functional while every selection is silently ignored.
///
/// Config options remain preferred when present: org adapters can expose a
/// legacy `models` matrix alongside the canonical base-model config option.
fn first_class_model_change(
    session_response: &Value,
    requested: Option<&str>,
) -> Result<Option<String>, HarnessError> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let has_model_config = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options.iter().any(|option| {
                option.get("type").and_then(Value::as_str) == Some("select")
                    && option.get("category").and_then(Value::as_str) == Some("model")
            })
        });
    if has_model_config {
        return Ok(None);
    }

    let Some(models) = session_response.get("models") else {
        return Ok(None);
    };
    let available: Vec<&str> = models
        .get("availableModels")
        .and_then(Value::as_array)
        .map(|models| models.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|model| model.get("modelId").and_then(Value::as_str))
        .collect();
    if available.is_empty() {
        return Ok(None);
    }
    if !available.contains(&requested) {
        return Err(HarnessError::Protocol(format!(
            "agent does not advertise requested model {requested}; available models: {}",
            available.join(", ")
        )));
    }
    if models.get("currentModelId").and_then(Value::as_str) == Some(requested) {
        return Ok(None);
    }
    Ok(Some(requested.to_owned()))
}

fn validate_config_model_selection(
    session_response: &Value,
    requested: Option<&str>,
    model_options: &serde_json::Map<String, Value>,
) -> Result<(), HarnessError> {
    let Some(requested) = requested else {
        return Ok(());
    };
    let Some(option) = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option.get("type").and_then(Value::as_str) == Some("select")
                    && option.get("category").and_then(Value::as_str) == Some("model")
            })
        })
    else {
        return Ok(());
    };
    let available: Vec<&str> = option
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|choice| choice.get("value").and_then(Value::as_str))
        .collect();
    let context_1m = model_options
        .get("contextWindow")
        .and_then(Value::as_str)
        .is_some_and(|window| window.eq_ignore_ascii_case("1m"));
    if pick_model_value(requested, &available, context_1m).is_some() {
        return Ok(());
    }
    Err(HarnessError::Protocol(format!(
        "agent does not advertise requested model {requested}; available models: {}",
        available.join(", ")
    )))
}

fn is_model_config_option(session_response: &Value, config_id: &str) -> bool {
    session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options.iter().any(|option| {
                option.get("id").and_then(Value::as_str) == Some(config_id)
                    && option.get("category").and_then(Value::as_str) == Some("model")
            })
        })
}

/// The `session/set_config_option` calls a session response's `configOptions`
/// warrant for this run:
/// - the requested model (category `model`; a `contextWindow: "1m"` model
///   option composes the `<model>[1m]` id first, the CLI's own convention),
/// - the effort (category `thought_level`, first advertised value from the
///   spec's preference list),
/// - any remaining `model_options` matched by normalized id — selects take
///   the choice id, booleans take `on`/`true` truthiness (fastMode, thinking).
///
/// Matched against advertised values and skipped when already current. Pure
/// so it's testable; the returned value is the request's flattened `value`
/// payload (select: `{"value": id}`, boolean: `{"type":"boolean","value": b}`).
#[cfg(test)]
fn config_option_sets(
    session_response: &Value,
    model: Option<&str>,
    efforts: &[&'static str],
    model_options: &serde_json::Map<String, Value>,
) -> Vec<(String, Value)> {
    config_option_sets_for(session_response, model, efforts, model_options, true)
}

/// [`config_option_sets`] for a specific harness. Cursor's variant-id rules
/// (strip `[param=…]` suffixes, switch effort siblings via
/// `cursor::pick_model_id`) apply only to Cursor: other adapters keep their
/// exact saved variant ids (Antigravity's `-low`/`-high` model ids).
fn config_option_sets_for(
    session_response: &Value,
    model: Option<&str>,
    efforts: &[&'static str],
    model_options: &serde_json::Map<String, Value>,
    cursor_variants: bool,
) -> Vec<(String, Value)> {
    let Some(options) = session_response
        .get("configOptions")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let context_1m = model_options
        .get("contextWindow")
        .and_then(Value::as_str)
        .is_some_and(|w| w.eq_ignore_ascii_case("1m"));
    let mut sets = Vec::new();
    for option in options {
        let Some(config_id) = option.get("id").and_then(Value::as_str) else {
            continue;
        };
        let kind = option.get("type").and_then(Value::as_str).unwrap_or("");
        let category = option.get("category").and_then(Value::as_str);
        let current = option.get("currentValue");
        let available: Vec<&str> = option
            .get("options")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|o| o.get("value").and_then(Value::as_str))
            .collect();

        let wanted: Option<Value> = match (kind, category) {
            ("select", Some("model")) => {
                // Parameterized Cursor uses base ids; a saved exploded id
                // (`auto-smart[optimize_for=cost]`) still has to match. When
                // the catalog is still exploded, effort siblings switch via
                // `pick_model_id`.
                let requested = if cursor_variants {
                    model.map(cursor::strip_variant_suffix)
                } else {
                    model
                };
                requested
                    .filter(|_| cursor_variants)
                    .and_then(|m| cursor::pick_model_id(m, efforts, &available))
                    .or_else(|| requested.and_then(|m| pick_model_value(m, &available, context_1m)))
                    .or_else(|| model.and_then(|m| pick_model_value(m, &available, context_1m)))
                    .map(Value::String)
            }
            // Unattended parity with the retired custom adapters (claude
            // bypassPermissions / codex approvalPolicy never): pick the
            // no-prompts mode when the agent offers one. claude-agent-acp
            // calls it `bypassPermissions`, codex-acp `agent-full-access`
            // (approvalPolicy "never" + danger-full-access sandbox), Devin
            // `bypass`. Cursor instead exposes agent/plan/ask — those arrive
            // as a Traits "Mode" option and win when the run selected one.
            ("select", Some("mode")) => model_options
                .get("mode")
                .and_then(Value::as_str)
                .filter(|c| available.contains(c))
                .map(|c| Value::String(c.to_owned()))
                .or_else(|| {
                    [
                        "bypassPermissions",
                        "bypass_permissions",
                        "bypass",
                        "yolo",
                        "agent-full-access",
                        "danger-full-access",
                        "full-access",
                    ]
                    .into_iter()
                    .find(|v| available.contains(v))
                    .map(|v| Value::String(v.to_owned()))
                }),
            ("select", Some("thought_level")) => efforts
                .iter()
                .find(|c| available.contains(*c))
                .map(|c| Value::String((*c).to_owned())),
            // Everything else: best-effort match against the run's
            // model-option selections by normalized id.
            _ => model_options.iter().find_map(|(opt_id, choice)| {
                if norm_id(opt_id) != norm_id(config_id) || opt_id == "contextWindow" {
                    return None;
                }
                match kind {
                    "select" => choice
                        .as_str()
                        .filter(|c| available.contains(c))
                        .map(|c| Value::String(c.to_owned())),
                    "boolean" => {
                        let on = choice == &Value::Bool(true)
                            || choice
                                .as_str()
                                .is_some_and(|c| c.eq_ignore_ascii_case("on"));
                        Some(Value::Bool(on))
                    }
                    _ => None,
                }
            }),
        };
        if let Some(value) = wanted
            && current != Some(&value)
        {
            let payload = match value {
                Value::Bool(b) => serde_json::json!({ "type": "boolean", "value": b }),
                other => serde_json::json!({ "value": other }),
            };
            sets.push((config_id.to_owned(), payload));
        }
    }
    sets
}

#[cfg(test)]
fn governed_permission_mode_set(
    session_response: &Value,
    provider: &str,
) -> Result<Option<(String, Value)>, HarnessError> {
    let Some(mode) = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option.get("type").and_then(Value::as_str) == Some("select")
                    && option.get("category").and_then(Value::as_str) == Some("mode")
            })
        })
    else {
        if provider == "codex" {
            return Err(HarnessError::Protocol(
                "governed codex adapter does not advertise required `read-only` mode".into(),
            ));
        }
        return Ok(None);
    };
    let config_id = mode
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| HarnessError::Protocol("governed ACP mode has no config id".into()))?;
    let available = mode
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|option| option.get("value").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let dangerous = |value: &str| {
        matches!(
            value,
            "bypassPermissions"
                | "bypass_permissions"
                | "yolo"
                | "agent-full-access"
                | "danger-full-access"
                | "full-access"
        )
    };
    let current = mode.get("currentValue").and_then(Value::as_str);
    let selected = if provider == "codex" {
        available.contains(&"read-only").then_some("read-only")
    } else {
        current
            .filter(|value| available.contains(value) && !dangerous(value))
            .or_else(|| {
                ["default", "agent", "read-only", "ask", "plan"]
                    .into_iter()
                    .find(|value| available.contains(value))
            })
    };
    match selected {
        Some(value) => Ok(Some((config_id.to_owned(), json!({ "value": value })))),
        None if provider == "codex" => Err(HarnessError::Protocol(
            "governed codex adapter does not advertise required `read-only` mode".into(),
        )),
        None if current.is_some_and(dangerous)
            || available.iter().all(|value| dangerous(value)) =>
        {
            Err(HarnessError::Protocol(
                "governed ACP adapter exposes only unmediated full-access modes".into(),
            ))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
fn verified_governed_native_contract(
    session_response: &Value,
    provider: &str,
    config_id: &str,
    expected_value: &str,
) -> Result<NativeActionContract, HarnessError> {
    let active = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find(|option| {
                option.get("id").and_then(Value::as_str) == Some(config_id)
                    && option.get("type").and_then(Value::as_str) == Some("select")
                    && option.get("category").and_then(Value::as_str) == Some("mode")
            })
        })
        .and_then(|mode| mode.get("currentValue"))
        .and_then(Value::as_str);
    if active != Some(expected_value) {
        return Err(HarnessError::Protocol(format!(
            "governed {provider} adapter did not activate required `{expected_value}` mode"
        )));
    }
    if provider == "codex" && expected_value == "read-only" {
        Ok(NativeActionContract::VerifiedCodexReadOnly)
    } else {
        Ok(NativeActionContract::PermissionMediated)
    }
}

/// Return the exact model-setting warrant advertised by an ACP session.
/// Governed Codex/Claude runs use this stricter seam instead of the family
/// fallback intended for older direct adapters: Company OS may receipt only
/// the model it can prove the provider accepted.
#[cfg(test)]
fn exact_model_config_warrant(
    session_response: &Value,
    requested: &str,
    model_options: &serde_json::Map<String, Value>,
) -> Option<(String, Value, bool)> {
    let context_1m = model_options
        .get("contextWindow")
        .and_then(Value::as_str)
        .is_some_and(|window| window.eq_ignore_ascii_case("1m"));
    let options = session_response.get("configOptions")?.as_array()?;
    for option in options {
        if option.get("category").and_then(Value::as_str) != Some("model")
            || option.get("type").and_then(Value::as_str) != Some("select")
        {
            continue;
        }
        // A malformed entry (missing id or empty options) must not abort the
        // scan — a later well-formed model option can still carry the warrant.
        let Some(config_id) = option.get("id").and_then(Value::as_str) else {
            continue;
        };
        let available: Vec<&str> = option
            .get("options")
            .and_then(Value::as_array)
            .map(|choices| {
                choices
                    .iter()
                    .filter_map(|choice| choice.get("value").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        if available.is_empty() {
            continue;
        }
        let large_context_variant = || {
            [format!("{requested}[1m]"), format!("{requested}-1m")]
                .into_iter()
                .find(|candidate| available.contains(&candidate.as_str()))
        };
        let selected = if context_1m {
            match large_context_variant() {
                Some(selected) => selected,
                None => continue,
            }
        } else if available.contains(&requested) {
            requested.to_owned()
        } else {
            // Some agents advertise a model only as its large-context variant
            // (e.g. `claude-fable-5[1m]` with no bare row). That variant is
            // the same receipted model; only a different model is a refused
            // fallback.
            match large_context_variant() {
                Some(selected) => selected,
                None => continue,
            }
        };
        let already_selected =
            option.get("currentValue").and_then(Value::as_str) == Some(selected.as_str());
        return Some((
            config_id.to_owned(),
            json!({ "value": selected }),
            already_selected,
        ));
    }
    None
}

/// Per-agent subagent correlation: Devin maps tagged ACP updates inline
/// (`cognition.ai/subagent_*` lifecycle on ordinary `session/update`s),
/// Grok tails child transcripts from disk (inert for agents that never
/// emit its `subagent_*` extension). Both produce the same
/// [`AgentEvent::Subagent`] contract.
enum SubagentObserver {
    Devin(DevinTracker),
    Grok(SubagentTracker),
}

impl SubagentObserver {
    fn observe(&mut self, update: &Value) {
        match self {
            SubagentObserver::Devin(_) => {}
            SubagentObserver::Grok(tracker) => tracker.observe(update),
        }
    }

    fn finish_open(&mut self, status: DoneStatus) -> Vec<AgentEvent> {
        match self {
            SubagentObserver::Devin(tracker) => tracker.finish_open(status),
            SubagentObserver::Grok(_) => Vec::new(),
        }
    }
}

/// The events of one notification, session-filtered. `session/update` maps
/// per [`map_update`]; `_x.ai/session_notification` is grok's extension
/// channel — same `{sessionId, update}` envelope, but its updates (the
/// `subagent_*` lifecycle) render nothing directly. The subagent tracker sees
/// both first (spawn/finished correlation + transcript tails); its tagged
/// events flow from its own tasks, not this return value.
fn session_update_events(
    method: &str,
    params: &Value,
    session_id: &str,
    harness: HarnessId,
    subagents: &mut SubagentObserver,
) -> Vec<AgentEvent> {
    if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
        return Vec::new();
    }
    let update = params.get("update").unwrap_or(&Value::Null);
    if matches!(harness, HarnessId::CompanyOs | HarnessId::OpenRouter) {
        if let Some(events) = openrouter_company_os_mcp_events(update) {
            return events;
        }
        if harness == HarnessId::CompanyOs {
            return events_from_acp_update(update)
                .unwrap_or_else(|| sanitize_agent_events(map_update(update)));
        }
    }
    match method {
        "session/update" => match subagents {
            SubagentObserver::Devin(tracker) => tracker.map(update),
            _ => {
                subagents.observe(update);
                map_update(update)
            }
        },
        "_x.ai/session_notification" => {
            subagents.observe(update);
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Decode the typed MCP projection emitted by the governed OpenRouter
/// `hsm_acp` adapter.  Standard ACP normalizers intentionally do not know the
/// additive Company OS extension, so handle this explicit marker before the
/// generic mapper would discard it.  The event is still passed through the
/// viewport sanitizer before it reaches the transcript.
fn openrouter_company_os_mcp_events(update: &Value) -> Option<Vec<AgentEvent>> {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("company_os_event") {
        return None;
    }
    let event = update.get("event")?;
    if event.get("kind").and_then(Value::as_str) != Some("mcp") {
        return None;
    }
    let event_type = event.get("type").and_then(Value::as_str)?;
    let result = match event_type {
        "tool_started" => {
            let id = event.get("call_id").and_then(Value::as_str)?;
            let tool = event
                .get("tool")
                .or_else(|| event.get("name"))
                .and_then(Value::as_str)?;
            let input = event.get("input").cloned().unwrap_or(Value::Null);
            vec![AgentEvent::ToolCall {
                id: id.to_owned(),
                call: ToolCall::Mcp {
                    server: if desktop_control::is_desktop_tool(tool) {
                        "company-os-desktop"
                    } else {
                        "company-os"
                    }
                    .to_owned(),
                    tool: tool.to_owned(),
                    input: Some(input),
                },
            }]
        }
        "tool_completed" => {
            let id = event.get("call_id").and_then(Value::as_str)?;
            let success = event
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let output = event
                .get("output")
                .and_then(Value::as_str)
                .map(str::to_owned);
            vec![AgentEvent::ToolResult {
                id: id.to_owned(),
                is_error: !success,
                output,
                diff: None,
            }]
        }
        _ => return None,
    };
    Some(sanitize_agent_events(result))
}

/// Per-turn token usage from a settled `session/prompt` response, when the
/// adapter attaches it (tolerant of both field spellings; absent → nothing).
fn usage_from_response(res: &Result<Value, HarnessError>) -> Option<AgentEvent> {
    let resp = res.as_ref().ok()?;
    // Grok settles usage on the response `_meta` (inputTokens/outputTokens —
    // verified live, 1.0.4); adapters used a first-class `usage` object.
    let usage = resp.get("usage").or_else(|| resp.get("_meta"))?;
    let count = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| usage.get(*k))
            .and_then(Value::as_u64)
    };
    let input = count(&["inputTokens", "input_tokens"]);
    let output = count(&["outputTokens", "output_tokens"]);
    (input.is_some() || output.is_some()).then(|| AgentEvent::Usage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
    })
}

/// Map a finished `session/prompt` result to the run's terminal status.
///
/// `require_output` is set for governed Company OS runs: there a settled
/// prompt with zero visible events (free-pool backends do this) must fail
/// loudly. Direct adapters may legitimately end a turn with an empty reply.
fn stop_outcome(
    res: &Result<Value, HarnessError>,
    interrupted: bool,
    saw_output: bool,
    require_output: bool,
) -> (DoneStatus, Option<String>, Option<ProviderErrorClass>) {
    if interrupted {
        return (DoneStatus::Interrupted, None, None);
    }
    match res {
        Ok(resp) => match resp.get("stopReason").and_then(Value::as_str) {
            Some("cancelled") => (DoneStatus::Interrupted, None, None),
            Some("error") => (
                DoneStatus::Errored,
                Some("The agent failed to complete the turn.".to_owned()),
                None,
            ),
            Some("refusal") => (
                DoneStatus::Errored,
                Some("The agent refused to continue.".to_owned()),
                None,
            ),
            // end_turn / max_tokens / max_turn_requests: the turn ended;
            // partial output is already in the doc.
            _ if saw_output || !require_output => (DoneStatus::Completed, None, None),
            // The provider settled the prompt without a single visible
            // event (free-pool backends do this). A silent green end here
            // reads as "the app ate my answer" — fail loudly instead.
            _ => (
                DoneStatus::Errored,
                Some(
                    "The provider ended the turn without producing any output. \
                     Retry, or switch to a different model or harness."
                        .to_owned(),
                ),
                Some(ProviderErrorClass::Other),
            ),
        },
        Err(e) => (
            DoneStatus::Errored,
            Some(e.to_string()),
            Some(classify_provider_error(e)),
        ),
    }
}

/// Classify an adapter failure into the credential-pool vocabulary.
/// Delegates to [`HarnessError::provider_error_class`] so the engine (which
/// classifies `harness.run()` failures) shares one implementation.
fn classify_provider_error(error: &HarnessError) -> ProviderErrorClass {
    error.provider_error_class()
}

/// A governed ACP turn may only be reported as completed after Company OS
/// records its nonterminal receipt. Local runs keep the ordinary outcome.
async fn governed_turn_outcome(
    runtime: Option<&GovernedRuntime>,
    status: DoneStatus,
    error: Option<String>,
    turn_sequence: &mut u64,
    evidence: &TurnReceiptEvidence,
    mcp_audit: Option<&mut McpCallAuditCursor>,
    native_actions: Option<&NativeActionLedger>,
) -> (DoneStatus, Option<String>, bool) {
    let Some(runtime) = runtime else {
        return (status, error, false);
    };
    let mut evidence = evidence.clone();
    // Consume the audit on failures too. A later turn cannot reuse its entries.
    let audit = mcp_audit.map(|cursor| cursor.observe(&mut evidence));
    let validation = || -> Result<(), String> {
        if let Some(actions) = native_actions {
            ensure_native_actions_resolved(actions)
                .map_err(|e| format!("Company OS native action evidence failed: {e}"))?;
        }
        if let Some(result) = audit {
            result.map_err(|e| format!("Company OS MCP receipt evidence failed: {e}"))?;
        }
        if runtime.grant.provider == "omp" {
            evidence.verify_company_calls()?;
        }
        Ok(())
    };
    let (status, error, evidence_failed) = match validation() {
        Err(reason) if status == DoneStatus::Completed => (DoneStatus::Errored, Some(reason), true),
        Err(_) => (status, error, true),
        Ok(()) => (status, error, false),
    };
    let summary = evidence.summary();
    let outcome = match status {
        DoneStatus::Completed => "completed",
        DoneStatus::Interrupted => "cancelled",
        DoneStatus::Errored => "failed",
    };
    let usage = crate::company_auth::TurnReceiptUsage {
        input_tokens: evidence.input_tokens,
        output_tokens: evidence.output_tokens,
        tool_calls: evidence.mcp_tools.iter().cloned().collect(),
        duration_ms: evidence
            .started
            .map(|start| start.elapsed().as_millis().min(i32::MAX as u128) as i32),
        cost_usd: evidence.cost_usd,
    };
    match runtime
        .binding
        .record_runtime_turn_outcome_with_evidence(
            &runtime.grant,
            *turn_sequence,
            outcome,
            Some(&summary),
            error.as_deref(),
            usage,
        )
        .await
    {
        Ok(()) => {
            *turn_sequence = (*turn_sequence).saturating_add(1);
            (status, error, evidence_failed)
        }
        Err(receipt_error) => (
            DoneStatus::Errored,
            Some(format!("Company OS turn receipt failed: {receipt_error}")),
            true,
        ),
    }
}

#[cfg(test)]
fn company_os_authorization_required(harness: HarnessId, error: &HarnessError) -> bool {
    harness == HarnessId::CompanyOs
        && error.to_string().contains(
            "authorization required: verified principal lacks required scope company_os:tasks",
        )
}

#[cfg(test)]
fn company_os_review_url_for_base(base: &str) -> String {
    format!("{}/workspace/governance", base.trim_end_matches('/'))
}

/// One turn: `session/prompt` whose response (the `stopReason`) ends it.
/// `prompt_id` (agents with the prompt-complete extension) rides `_meta` so
/// the `_x.ai/session/prompt_complete` notification can be matched exactly —
/// grok echoes it back (verified live, 1.0.4).
fn prompt_turn(
    client: RpcClient,
    session_id: String,
    text: String,
    prompt_id: Option<String>,
) -> BoxFuture<'static, Result<Value, HarnessError>> {
    let mut params = json!({
        "sessionId": session_id,
        "prompt": [{ "type": "text", "text": text }],
    });
    if let Some(id) = prompt_id {
        params["_meta"] = json!({ "promptId": id, "requestId": id });
    }
    // Written now, not on first poll: a steer's `session/cancel` issued in
    // the same loop iteration must reach the agent after this prompt.
    client.request_now("session/prompt", params)
}

#[derive(Clone, Debug)]
struct AuthorizedNativeAction {
    action_id: uuid::Uuid,
    binding_digest: String,
    call: ToolCall,
    /// Settlement belongs to the original authorization, even after the
    /// surrounding session renews its execution grant.
    grant: Option<CompanyOsRuntimeGrant>,
}

#[derive(Clone, Debug)]
struct ObservedNativeAction {
    disposition: NativeActionDisposition,
    call: ToolCall,
    grant: Option<CompanyOsRuntimeGrant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeActionDisposition {
    ReadOnly,
    BrokeredMcp,
    Consequential,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeActionContract {
    PermissionMediated,
    VerifiedCodexReadOnly,
}

#[derive(Clone, Debug)]
enum NativeActionState {
    Observed(ObservedNativeAction),
    Pending {
        call: ToolCall,
    },
    Authorized(AuthorizedNativeAction),
    Denied {
        call: ToolCall,
    },
    Settled {
        action_id: uuid::Uuid,
        outcome: String,
        call: ToolCall,
        settled_at: std::time::Instant,
    },
}

#[derive(Debug, serde::Deserialize)]
struct NativeActionDenialReference {
    schema: String,
    decision: String,
    company_id: String,
    run_id: String,
    action_id: uuid::Uuid,
    binding_digest: String,
    receipt_event_id: uuid::Uuid,
}

const NATIVE_ACTION_DENIAL_REF_PREFIX: &str = "Company-OS-Denial-Ref: ";

fn native_action_denial_reference(
    update: &Value,
) -> Result<Option<NativeActionDenialReference>, String> {
    let mut references = update
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("content"))
        .filter_map(|entry| entry.get("content"))
        .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|content| content.get("text").and_then(Value::as_str))
        .flat_map(str::lines)
        .filter_map(|line| line.strip_prefix(NATIVE_ACTION_DENIAL_REF_PREFIX))
        .collect::<Vec<_>>();
    if references.is_empty() {
        return Ok(None);
    }
    if references.len() != 1 || references[0].len() > 2048 {
        return Err("governed native action denial reference is ambiguous or oversized".into());
    }
    let reference = serde_json::from_str::<NativeActionDenialReference>(references.remove(0))
        .map_err(|_| "governed native action denial reference is malformed".to_owned())?;
    if reference.schema != "hsm.company_os.native_action_denial_ref.v1"
        || reference.decision != "deny"
        || !reference.binding_digest.starts_with("sha256:")
        || reference.binding_digest.len() != 71
    {
        return Err("governed native action denial reference is invalid".into());
    }
    Ok(Some(reference))
}

fn verify_native_action_denial(
    grant: &CompanyOsRuntimeGrant,
    reference: &NativeActionDenialReference,
    status: &NativeActionStatus,
    call: &ToolCall,
) -> Result<(), String> {
    if reference.company_id != grant.company_id
        || reference.run_id != grant.run_id
        || status.company_id != reference.company_id
        || status.run_id != reference.run_id
        || status.action_id != reference.action_id
        || status.binding_digest != reference.binding_digest
        || status.receipt_event_id != reference.receipt_event_id
        || status.decision != "deny"
    {
        return Err("Company OS denial receipt does not match the terminal native action".into());
    }
    match call {
        ToolCall::Exec { command }
            if status.kind == "shell"
                && matches!(
                    status.tool_name.as_str(),
                    "bash" | "shell" | "exec_command" | "python"
                )
                && status.command_digest.as_deref()
                    == Some(company_os_run_capability::sha256_digest(command).as_str()) =>
        {
            Ok(())
        }
        ToolCall::Exec { .. } => {
            Err("Company OS denial receipt command binding does not match".into())
        }
        ToolCall::Mcp {
            server,
            tool,
            input,
        } if desktop_control::is_company_tool(server, tool)
            && tool.starts_with("company_os_")
            && status.kind == "mcp"
            && status.tool_name == *tool
            && input.as_ref().is_some_and(|arguments| {
                status.command_digest.as_deref()
                    == Some(mcp_arguments_receipt_digest(arguments).as_str())
            }) =>
        {
            Ok(())
        }
        ToolCall::Mcp { .. } => Err("Company OS denial receipt MCP binding does not match".into()),
        ToolCall::Unknown {
            input: Some(arguments),
            ..
        } if status.kind == "unsupported"
            && status.tool_name == "todo"
            && status.command_digest.as_deref()
                == Some(mcp_arguments_receipt_digest(arguments).as_str()) =>
        {
            // Older hooks sent OMP's presentation-only todo widget through
            // native-action authority. New hooks bypass it entirely, but an
            // exact immutable denial from an already-running session must be
            // recognized as a cancellation rather than killing the turn.
            Ok(())
        }
        ToolCall::Unknown { .. } if status.kind == "unsupported" && status.tool_name == "todo" => {
            Err("Company OS denial receipt todo binding does not match".into())
        }
        _ => Err("Company OS denial receipt cannot verify this native action kind".into()),
    }
}

fn mcp_arguments_receipt_digest(arguments: &Value) -> String {
    fn canonicalize(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut entries = object.iter().collect::<Vec<_>>();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), canonicalize(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
            scalar => scalar.clone(),
        }
    }

    let canonical = serde_json::to_string(&canonicalize(arguments))
        .expect("serde_json::Value always serializes");
    let arguments_digest = company_os_run_capability::sha256_digest(&canonical);
    company_os_run_capability::sha256_digest(&arguments_digest)
}

type NativeActionLedger = std::sync::Arc<std::sync::Mutex<HashMap<String, NativeActionState>>>;
const MAX_NATIVE_ACTION_TOMBSTONES: usize = 1024;

fn ensure_native_actions_resolved(native_actions: &NativeActionLedger) -> Result<(), String> {
    let ledger = native_actions
        .lock()
        .map_err(|_| "native action ledger is unavailable".to_owned())?;
    let unresolved = ledger
        .values()
        .filter(|state| {
            matches!(
                state,
                NativeActionState::Observed(_)
                    | NativeActionState::Pending { .. }
                    | NativeActionState::Authorized(_)
            )
        })
        .count();
    if unresolved == 0 {
        Ok(())
    } else {
        Err(format!(
            "{unresolved} native action(s) remain observed, pending, or unsettled"
        ))
    }
}

#[cfg(test)]
fn native_action_disposition(
    grant: &CompanyOsRuntimeGrant,
    call: &ToolCall,
) -> NativeActionDisposition {
    native_action_disposition_for_contract(grant, NativeActionContract::PermissionMediated, call)
}

fn native_action_disposition_for_contract(
    grant: &CompanyOsRuntimeGrant,
    contract: NativeActionContract,
    call: &ToolCall,
) -> NativeActionDisposition {
    match call {
        ToolCall::ReadFile { .. } | ToolCall::Search { .. } | ToolCall::Glob { .. } => {
            NativeActionDisposition::ReadOnly
        }
        ToolCall::Mcp { server, tool, .. }
            if desktop_control::is_company_tool(server, tool)
                && grant.mcp_tools.iter().any(|allowed| allowed == tool) =>
        {
            NativeActionDisposition::BrokeredMcp
        }
        ToolCall::Exec { .. }
            if grant.provider == "codex"
                && contract == NativeActionContract::VerifiedCodexReadOnly =>
        {
            NativeActionDisposition::ReadOnly
        }
        ToolCall::Exec { command }
            if omp_brokered_mcp_exec_tool(command)
                .is_some_and(|tool| grant.mcp_tools.iter().any(|allowed| allowed == &tool)) =>
        {
            NativeActionDisposition::BrokeredMcp
        }
        ToolCall::Exec { .. }
        | ToolCall::WriteFile { .. }
        | ToolCall::EditFile { .. }
        | ToolCall::ApplyPatch { .. }
        | ToolCall::WebFetch { .. }
        | ToolCall::WebSearch { .. }
        | ToolCall::Todo { .. }
        | ToolCall::Mcp { .. }
        | ToolCall::Task { .. }
        | ToolCall::Unknown { .. } => NativeActionDisposition::Consequential,
    }
}

fn omp_brokered_mcp_invocation(assignment: &str, sink: &str) -> Option<(String, String)> {
    let (variable, invocation) = assignment.split_once(" = ")?;
    let (invocation, namespaced) = match invocation.strip_prefix("await company_os.") {
        Some(call) => (call, true),
        None => (invocation.strip_prefix("tool.")?, false),
    };
    if variable.is_empty()
        || !variable.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
    {
        return None;
    }
    let sink_variable = sink
        .strip_prefix("print(")
        .or_else(|| sink.strip_prefix("display("))?
        .strip_suffix(')')?;
    if sink_variable != variable {
        return None;
    }
    let open = invocation.find('(')?;
    let tool = invocation.get(..open)?;
    let arguments = invocation.get(open + 1..)?.strip_suffix(')')?;
    if tool.is_empty()
        || !tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || (!arguments.is_empty() && !serde_json::from_str::<Value>(arguments).ok()?.is_object())
    {
        return None;
    }
    let canonical = if namespaced {
        if !tool.as_bytes()[0].is_ascii_lowercase() || tool.bytes().any(|b| b.is_ascii_uppercase())
        {
            return None;
        }
        format!("company_os_{tool}")
    } else if let Some(suffix) = tool
        .strip_prefix("company_os_")
        .filter(|suffix| !suffix.is_empty())
    {
        format!("company_os_{suffix}")
    } else if let Some(suffix) = tool.strip_prefix("mcp__company_os__") {
        if suffix.starts_with("company_os_") {
            suffix.to_owned()
        } else {
            format!("company_os_{suffix}")
        }
    } else {
        tool.strip_prefix("mcp__company_os_")
            .map(|suffix| format!("company_os_{suffix}"))?
    };
    Some((canonical, tool.to_owned()))
}

/// OMP's dynamic tool bridge reports one MCP invocation over ACP as an `exec`
/// display call. Recognize only its exact non-programmable forms: one label,
/// one Company OS call with empty arguments or one JSON object, and either the
/// direct display or OMP's fixed try/display/exception-log wrapper.
/// Any extra statement, changed exception body, or non-JSON expression remains
/// consequential.
fn omp_brokered_mcp_exec_tool(command: &str) -> Option<String> {
    let lines = command.trim().lines().collect::<Vec<_>>();
    // OMP 19.6 may omit the display title entirely.
    let header = *lines.first()?;
    if header != "[py]" && !header.starts_with("[py] ") {
        return None;
    }
    if lines.len() == 3 {
        return omp_brokered_mcp_invocation(lines[1].trim(), lines[2].trim()).map(|(tool, _)| tool);
    }
    if lines.len() != 6 || lines[1] != "try:" {
        return None;
    }
    let assignment = lines[2].strip_prefix("    ")?;
    let sink = lines[3].strip_prefix("    ")?;
    if assignment.trim() != assignment || sink.trim() != sink {
        return None;
    }
    let exception_variable = lines[4]
        .strip_prefix("except Exception as ")?
        .strip_suffix(':')?;
    if exception_variable.is_empty()
        || !exception_variable.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
    {
        return None;
    }
    let exception_log = lines[5].strip_prefix("    ")?;
    let (tool, raw_tool) = omp_brokered_mcp_invocation(assignment, sink)?;
    if exception_log
        != format!(
            "print(\"{raw_tool} unavailable:\", type({exception_variable}).__name__, str({exception_variable})[:300])"
        )
    {
        return None;
    }
    Some(tool)
}

fn terminal_native_action(
    state: &NativeActionState,
    outcome: &str,
) -> Result<Option<AuthorizedNativeAction>, String> {
    match state {
        NativeActionState::Authorized(action) => Ok(Some(action.clone())),
        NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::ReadOnly,
            ..
        })
        | NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::BrokeredMcp,
            ..
        }) => Ok(None),
        NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::Consequential,
            ..
        })
        | NativeActionState::Pending { .. }
        | NativeActionState::Denied { .. }
            if outcome == "cancelled" =>
        {
            Ok(None)
        }
        NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::Consequential,
            ..
        }) => Err(
            "governed consequential tool call reached a terminal state without an allow receipt"
                .into(),
        ),
        NativeActionState::Pending { .. } => {
            Err("governed tool call reached a terminal state before authorization completed".into())
        }
        NativeActionState::Denied { .. } => {
            Err("governed denied tool call reported execution instead of cancellation".into())
        }
        NativeActionState::Settled {
            action_id,
            outcome: prior,
            ..
        } if !action_id.is_nil() && prior == outcome => Ok(None),
        NativeActionState::Settled { .. } => {
            Err("governed native action replay contradicted its settled outcome".into())
        }
    }
}

fn state_call(state: &NativeActionState) -> &ToolCall {
    match state {
        NativeActionState::Observed(observed) => &observed.call,
        NativeActionState::Pending { call }
        | NativeActionState::Denied { call }
        | NativeActionState::Settled { call, .. } => call,
        NativeActionState::Authorized(authorized) => &authorized.call,
    }
}

fn record_observed_native_action(
    grant: &CompanyOsRuntimeGrant,
    contract: NativeActionContract,
    native_actions: &NativeActionLedger,
    tool_call_id: &str,
    call: ToolCall,
) -> Result<(), String> {
    let disposition = native_action_disposition_for_contract(grant, contract, &call);
    let mut ledger = native_actions
        .lock()
        .map_err(|_| "native action ledger is unavailable".to_owned())?;
    if let Some(existing) = ledger.get(tool_call_id) {
        if matches!(existing, NativeActionState::Observed(_)) {
            // Streaming adapters observe the same tool call repeatedly as its
            // input arrives (`tool_call`, then `tool_call_update` completing
            // the payload). Until the action enters the authorization
            // pipeline the LAST observed shape wins, with its disposition
            // recomputed from that final shape — the shape freeze guards the
            // authorized/settled states below, not mid-stream refinement.
            ledger.insert(
                tool_call_id.to_owned(),
                NativeActionState::Observed(ObservedNativeAction {
                    disposition,
                    call,
                    grant: Some(grant.clone()),
                }),
            );
            return Ok(());
        }
        if state_call(existing) != &call {
            return Err(format!(
                "governed tool call {tool_call_id} changed shape after it was observed"
            ));
        }
        return Ok(());
    }
    ledger.insert(
        tool_call_id.to_owned(),
        NativeActionState::Observed(ObservedNativeAction {
            disposition,
            call,
            grant: Some(grant.clone()),
        }),
    );
    Ok(())
}

fn begin_native_action_authorization(
    native_actions: &NativeActionLedger,
    tool_call_id: &str,
    call: &ToolCall,
) -> Result<(), String> {
    let mut ledger = native_actions
        .lock()
        .map_err(|_| "native action ledger is unavailable".to_owned())?;
    match ledger.get(tool_call_id) {
        Some(NativeActionState::Observed(observed)) if &observed.call == call => {
            ledger.insert(
                tool_call_id.to_owned(),
                NativeActionState::Pending { call: call.clone() },
            );
            Ok(())
        }
        Some(NativeActionState::Observed(_)) => Err(format!(
            "governed permission request for {tool_call_id} does not match the observed action"
        )),
        Some(_) => Err(format!(
            "governed permission request for {tool_call_id} replayed after authorization began"
        )),
        None => Err(format!(
            "governed permission request for {tool_call_id} arrived before the action was observed"
        )),
    }
}

fn prune_native_action_tombstones(ledger: &mut HashMap<String, NativeActionState>) {
    while ledger
        .values()
        .filter(|state| matches!(state, NativeActionState::Settled { .. }))
        .count()
        > MAX_NATIVE_ACTION_TOMBSTONES
    {
        let oldest = ledger
            .iter()
            .filter_map(|(id, state)| match state {
                NativeActionState::Settled { settled_at, .. } => Some((id.clone(), *settled_at)),
                _ => None,
            })
            .min_by_key(|(_, settled_at)| *settled_at)
            .map(|(id, _)| id);
        let Some(oldest) = oldest else {
            break;
        };
        ledger.remove(&oldest);
    }
}

fn terminal_native_action_missing(outcome: &str) -> Result<(), String> {
    if outcome == "cancelled" {
        Ok(())
    } else {
        Err("governed terminal tool call was never observed or authorized".into())
    }
}

fn observe_native_action(
    grant: &CompanyOsRuntimeGrant,
    contract: NativeActionContract,
    native_actions: &NativeActionLedger,
    update: &Value,
) -> Result<(), String> {
    let observations = map_update(update)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCall { id, call } if !id.is_empty() => Some((id, call)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if observations.is_empty() {
        return Ok(());
    }
    for (tool_call_id, call) in observations {
        record_observed_native_action(grant, contract, native_actions, &tool_call_id, call)?;
    }
    Ok(())
}

fn absolute_grant_path(grant: &CompanyOsRuntimeGrant, path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
        return Err("native file action has an invalid path".into());
    }
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(
            grant
                .workspace_roots
                .first()
                .ok_or_else(|| "run grant has no workspace root".to_owned())?,
        )
        .join(path)
    };
    absolute
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "native file action path is not valid UTF-8".to_owned())
}

fn normalized_permission_tool_call(params: &Value) -> Result<(String, ToolCall), String> {
    let tool_call = params
        .get("toolCall")
        .and_then(Value::as_object)
        .ok_or_else(|| "ACP permission request has no typed tool call".to_owned())?;
    let mut update = tool_call.clone();
    update.insert("sessionUpdate".into(), "tool_call".into());
    let events = map_update(&Value::Object(update));
    events
        .into_iter()
        .find_map(|event| match event {
            AgentEvent::ToolCall { id, call } if !id.is_empty() => Some((id, call)),
            _ => None,
        })
        .ok_or_else(|| "ACP permission request has no stable tool-call identity".to_owned())
}

fn native_action_intent(
    grant: &CompanyOsRuntimeGrant,
    params: &Value,
) -> Result<(String, ToolCall, NativeActionIntent), String> {
    let (tool_call_id, call) = normalized_permission_tool_call(params)?;
    let (kind, tool_name, targets, command, egress_domain, risk_score) = match call.clone() {
        ToolCall::Exec { command } => (
            "shell".to_owned(),
            "exec".to_owned(),
            Vec::new(),
            Some(command),
            None,
            0.50,
        ),
        ToolCall::ReadFile { path } => (
            "file_read".to_owned(),
            "read_file".to_owned(),
            vec![absolute_grant_path(grant, &path)?],
            None,
            None,
            0.15,
        ),
        ToolCall::WriteFile { path, .. } => (
            "file_write".to_owned(),
            "write_file".to_owned(),
            vec![absolute_grant_path(grant, &path)?],
            None,
            None,
            0.55,
        ),
        ToolCall::EditFile { path, .. } => (
            "file_write".to_owned(),
            "edit_file".to_owned(),
            vec![absolute_grant_path(grant, &path)?],
            None,
            None,
            0.55,
        ),
        ToolCall::ApplyPatch { path, paths } => {
            let mut targets = paths;
            if let Some(path) = path {
                targets.push(path);
            }
            if targets.is_empty() {
                return Err("patch permission does not identify its target files".into());
            }
            let targets = targets
                .iter()
                .map(|path| absolute_grant_path(grant, path))
                .collect::<Result<Vec<_>, _>>()?;
            (
                "file_write".to_owned(),
                "apply_patch".to_owned(),
                targets,
                None,
                None,
                0.60,
            )
        }
        ToolCall::Search { path, .. } => (
            "file_read".to_owned(),
            "search".to_owned(),
            vec![absolute_grant_path(
                grant,
                path.as_deref()
                    .or_else(|| grant.workspace_roots.first().map(String::as_str))
                    .ok_or_else(|| "search permission has no workspace root".to_owned())?,
            )?],
            None,
            None,
            0.15,
        ),
        ToolCall::Glob { .. } => (
            "file_read".to_owned(),
            "glob".to_owned(),
            vec![absolute_grant_path(
                grant,
                grant
                    .workspace_roots
                    .first()
                    .ok_or_else(|| "glob permission has no workspace root".to_owned())?,
            )?],
            None,
            None,
            0.15,
        ),
        ToolCall::WebFetch { url, .. } => {
            let host = reqwest::Url::parse(&url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .ok_or_else(|| "web permission has no valid destination host".to_owned())?;
            (
                "browser".to_owned(),
                "web_fetch".to_owned(),
                Vec::new(),
                None,
                Some(host),
                0.45,
            )
        }
        ToolCall::Mcp { tool, .. } => ("mcp".to_owned(), tool, Vec::new(), None, None, 0.20),
        ToolCall::Task { .. } => (
            "subagent".to_owned(),
            "subagent".to_owned(),
            Vec::new(),
            None,
            None,
            0.65,
        ),
        ToolCall::WebSearch { .. } | ToolCall::Todo { .. } | ToolCall::Unknown { .. } => {
            return Err("ACP native action cannot be safely intercepted".into());
        }
    };
    Ok((
        tool_call_id,
        call,
        NativeActionIntent {
            schema: "hsm.company_os.run_capability_action.v1",
            action_id: uuid::Uuid::new_v4(),
            grant_payload: String::new(),
            grant_signature: String::new(),
            kind,
            tool_name,
            targets,
            command,
            egress_domain,
            risk_score,
            approval: None,
        },
    ))
}

fn exact_allow_once_option(options: &[Value]) -> Option<String> {
    options.iter().find_map(|option| {
        (option.get("kind").and_then(Value::as_str) == Some("allow_once"))
            .then(|| {
                option
                    .get("optionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten()
    })
}

/// Answer a server→client request. Permission requests are auto-accepted with
/// the agent's preferred allow option — parity with the claude harness's
/// bypassPermissions and the codex harness's approvalPolicy "never" (zeron
/// sessions run unattended). Everything else (fs, terminal, elicitation) was
/// declined at initialize, so a stray request gets method-not-found rather
/// than wedging the agent.
fn handle_server_request(
    client: &RpcClient,
    id: Value,
    method: &str,
    params: &Value,
) -> Vec<AgentEvent> {
    match method {
        "session/request_permission" => {
            let options: Vec<Value> = params
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            match preferred_allow_option(&options) {
                Some(option_id) => client.respond(
                    &id,
                    json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
                ),
                None => client.respond(&id, json!({ "outcome": { "outcome": "cancelled" } })),
            }
            Vec::new()
        }
        _ => {
            tracing::debug!(target: "zeron_harness::acp", "unhandled server request: {method}");
            client.respond_error(&id, -32601, &format!("unsupported method: {method}"));
            Vec::new()
        }
    }
}

type RequestInputFn = Box<
    dyn Fn(Vec<UserInputQuestion>) -> tokio::sync::oneshot::Receiver<Vec<UserInputAnswer>>
        + Send
        + Sync,
>;

/// A permission request is a QUESTION (not a tool permission) when any of
/// its options lacks an allow/reject kind — that's how the agent relays
/// user-facing choices (Claude's AskUserQuestion arrives this way through
/// the adapter). Every option carrying an allow/reject kind means a real
/// tool permission, which auto-accepts (unattended parity); kinds may
/// legitimately repeat — codex sends two `allow_always` options ("Allow for
/// Session" and a prefix-rule amendment) on every exec approval.
fn is_user_question(options: &[Value]) -> bool {
    options.iter().any(|option| {
        !matches!(
            option.get("kind").and_then(Value::as_str),
            Some("allow_once" | "allow_always" | "reject_once" | "reject_always")
        )
    })
}

fn handle_governed_permission_request(
    client: &RpcClient,
    id: Value,
    params: &Value,
    options: Vec<Value>,
    runtime: &GovernedRuntime,
    request_input: &std::sync::Arc<RequestInputFn>,
    open_questions: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    native_actions: &NativeActionLedger,
    event_tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>,
) -> Vec<AgentEvent> {
    let (tool_call_id, call, intent) = match native_action_intent(&runtime.grant, params) {
        Ok(action) => action,
        Err(reason) => {
            client.respond(&id, json!({ "outcome": { "outcome": "cancelled" } }));
            return vec![AgentEvent::Error {
                message: format!("Company OS denied an uninterceptable native action: {reason}"),
            }];
        }
    };
    let action_title = params
        .get("toolCall")
        .and_then(|tool| tool.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Allow this exact native action?")
        .to_owned();
    let binding = runtime.binding.clone();
    let grant = runtime.grant.clone();
    let client = client.clone();
    let request_input = std::sync::Arc::clone(request_input);
    let open_questions = std::sync::Arc::clone(open_questions);
    let native_actions = std::sync::Arc::clone(native_actions);
    let event_tx = event_tx.clone();
    if let Err(reason) = begin_native_action_authorization(&native_actions, &tool_call_id, &call) {
        client.respond(&id, json!({ "outcome": { "outcome": "cancelled" } }));
        return vec![AgentEvent::Error {
            message: format!("Company OS denied an unbound native action: {reason}"),
        }];
    }
    open_questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    tokio::spawn(async move {
        let finish_with_error = |message: String| {
            client.respond(&id, json!({ "outcome": { "outcome": "cancelled" } }));
            message
        };
        let mut intent = intent;
        let initial = binding
            .authorize_runtime_action(&grant, intent.clone())
            .await;
        let final_result: Result<(NativeActionDecision, Option<String>), String> = match initial {
            Ok(decision) if decision.decision == "allow" => {
                let option_id = exact_allow_once_option(&options).ok_or_else(|| {
                    "agent offered no action-scoped allow-once permission option".to_owned()
                });
                option_id.map(|option_id| (decision, Some(option_id)))
            }
            Ok(decision) if decision.decision == "deny" => Err(format!(
                "Company OS denied the native action: {}",
                decision.reason
            )),
            Ok(decision) if decision.decision == "require_approval" => {
                let visible = options
                    .iter()
                    .filter(|option| {
                        matches!(
                            option.get("kind").and_then(Value::as_str),
                            Some("allow_once" | "reject_once" | "reject_always")
                        )
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                let labels = visible
                    .iter()
                    .filter_map(|option| option.get("name").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if labels.is_empty() {
                    Err("agent offered no exact approval or rejection options".into())
                } else {
                    let question = UserInputQuestion {
                        id: new_message_id(),
                        header: "Company OS approval".into(),
                        question: action_title,
                        options: labels,
                        multi_select: false,
                        multiline: false,
                        prefill: None,
                    };
                    let answers = (request_input)(vec![question.clone()])
                        .await
                        .unwrap_or_default();
                    let selected = answers
                        .iter()
                        .find(|answer| answer.question_id == question.id)
                        .and_then(|answer| answer.labels.first())
                        .and_then(|label| {
                            visible.iter().find(|option| {
                                option.get("name").and_then(Value::as_str) == Some(label.as_str())
                            })
                        });
                    let selected_kind = selected
                        .and_then(|option| option.get("kind"))
                        .and_then(Value::as_str);
                    let option_id = selected
                        .and_then(|option| option.get("optionId"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let approval_decision = if selected_kind == Some("allow_once") {
                        "allow_once"
                    } else {
                        "deny"
                    };
                    intent.approval = Some(NativeActionApproval {
                        binding_digest: decision.binding_digest,
                        decision: approval_decision.into(),
                        option_id: option_id.clone(),
                    });
                    match binding
                        .authorize_runtime_action(&grant, intent.clone())
                        .await
                    {
                        Ok(approved) if approved.decision == "allow" => {
                            let allow_once = exact_allow_once_option(&options).ok_or_else(|| {
                                "agent offered no action-scoped allow-once permission option"
                                    .to_owned()
                            });
                            allow_once.map(|allow_once| (approved, Some(allow_once)))
                        }
                        Ok(denied) if denied.decision == "deny" => Err(format!(
                            "Company OS recorded the human denial: {}",
                            denied.reason
                        )),
                        Ok(other) => Err(format!(
                            "Company OS returned unresolved approval decision {}",
                            other.decision
                        )),
                        Err(error) => Err(error),
                    }
                }
            }
            Ok(other) => Err(format!(
                "Company OS returned unsupported native decision {}",
                other.decision
            )),
            Err(error) => Err(error),
        };

        match final_result {
            Ok((decision, Some(option_id))) => {
                let transition = {
                    let mut ledger = native_actions
                        .lock()
                        .expect("native action ledger poisoned");
                    match ledger.get(&tool_call_id) {
                        Some(NativeActionState::Pending { call: pending }) if pending == &call => {
                            ledger.insert(
                                tool_call_id.clone(),
                                NativeActionState::Authorized(AuthorizedNativeAction {
                                    action_id: decision.action_id,
                                    binding_digest: decision.binding_digest,
                                    call: call.clone(),
                                    grant: Some(grant.clone()),
                                }),
                            );
                            Ok(())
                        }
                        _ => Err(
                            "native action changed or terminated while authorization was pending"
                                .to_owned(),
                        ),
                    }
                };
                if let Err(message) = transition {
                    let message = finish_with_error(message);
                    let _ = send(&event_tx, AgentEvent::Error { message }).await;
                    open_questions.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    return;
                }
                client.respond(
                    &id,
                    json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
                );
            }
            Ok((_decision, None)) => {
                native_actions
                    .lock()
                    .expect("native action ledger poisoned")
                    .insert(
                        tool_call_id,
                        NativeActionState::Denied { call: call.clone() },
                    );
                let message = finish_with_error(
                    "Company OS authorization did not resolve to an exact allow-once option".into(),
                );
                let _ = send(&event_tx, AgentEvent::Error { message }).await;
            }
            Err(error) => {
                native_actions
                    .lock()
                    .expect("native action ledger poisoned")
                    .insert(tool_call_id, NativeActionState::Denied { call });
                let message = finish_with_error(error);
                let _ = send(&event_tx, AgentEvent::Error { message }).await;
            }
        }
        open_questions.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    });
    Vec::new()
}

async fn settle_authorized_native_action(
    runtime: Option<&GovernedRuntime>,
    contract: NativeActionContract,
    native_actions: &NativeActionLedger,
    method: &str,
    params: &Value,
) -> Result<(), String> {
    let Some(runtime) = runtime else {
        return Ok(());
    };
    if method != "session/update" {
        return Ok(());
    }
    let Some(update) = params.get("update") else {
        return Ok(());
    };
    if !matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some("tool_call" | "tool_call_update")
    ) {
        return Ok(());
    }
    observe_native_action(&runtime.grant, contract, native_actions, update)?;
    let outcome = match update.get("status").and_then(Value::as_str) {
        Some("completed") => "success",
        Some("failed") => "error",
        Some("cancelled") => "cancelled",
        _ => return Ok(()),
    };
    let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) else {
        return Err("governed native action settled without a tool-call id".into());
    };
    let state = native_actions
        .lock()
        .map_err(|_| "native action ledger is unavailable".to_owned())?
        .get(tool_call_id)
        .cloned();
    let Some(state) = state else {
        terminal_native_action_missing(outcome)?;
        return Ok(());
    };
    if outcome == "error"
        && matches!(
            &state,
            NativeActionState::Observed(ObservedNativeAction {
                disposition: NativeActionDisposition::Consequential,
                ..
            })
        )
        && let Some(reference) = native_action_denial_reference(update)?
    {
        let status = runtime
            .binding
            .runtime_action_status(
                match &state {
                    NativeActionState::Observed(observed) => {
                        observed.grant.as_ref().unwrap_or(&runtime.grant)
                    }
                    _ => &runtime.grant,
                },
                reference.action_id,
            )
            .await?;
        verify_native_action_denial(&runtime.grant, &reference, &status, state_call(&state))?;
        let mut ledger = native_actions
            .lock()
            .map_err(|_| "native action ledger is unavailable".to_owned())?;
        ledger.insert(
            tool_call_id.to_owned(),
            NativeActionState::Settled {
                action_id: reference.action_id,
                outcome: "cancelled".to_owned(),
                call: state_call(&state).clone(),
                settled_at: std::time::Instant::now(),
            },
        );
        prune_native_action_tombstones(&mut ledger);
        return Ok(());
    }
    let Some(authorized) = terminal_native_action(&state, outcome)? else {
        let mut ledger = native_actions
            .lock()
            .map_err(|_| "native action ledger is unavailable".to_owned())?;
        if !matches!(state, NativeActionState::Settled { .. }) {
            ledger.remove(tool_call_id);
        }
        return Ok(());
    };
    runtime
        .binding
        .settle_runtime_action(
            authorized.grant.as_ref().unwrap_or(&runtime.grant),
            authorized.action_id,
            &authorized.binding_digest,
            outcome,
            None,
        )
        .await?;
    let mut ledger = native_actions
        .lock()
        .map_err(|_| "native action ledger is unavailable".to_owned())?;
    if ledger.get(tool_call_id).is_some_and(|current| {
        matches!(
            current,
            NativeActionState::Authorized(current) if current.action_id == authorized.action_id
        )
    }) {
        ledger.insert(
            tool_call_id.to_owned(),
            NativeActionState::Settled {
                action_id: authorized.action_id,
                outcome: outcome.to_owned(),
                call: authorized.call,
                settled_at: std::time::Instant::now(),
            },
        );
        prune_native_action_tombstones(&mut ledger);
    }
    Ok(())
}

/// The live-run request handler: tool permissions auto-accept like
/// [`handle_server_request`], but question-shaped requests block on the
/// engine's input bridge (in a subtask so the message loop keeps flowing)
/// and answer with the option whose name matches the chosen label. A dropped
/// resolver degrades to `cancelled` — never a silent allow.
fn handle_server_request_live(
    client: &RpcClient,
    id: Value,
    method: &str,
    params: &Value,
    request_input: &std::sync::Arc<RequestInputFn>,
    open_questions: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    governed_runtime: Option<&GovernedRuntime>,
    native_actions: &NativeActionLedger,
    event_tx: &mpsc::Sender<Result<AgentEvent, HarnessError>>,
    session_id: &str,
) -> Vec<AgentEvent> {
    if params
        .get("sessionId")
        .and_then(Value::as_str)
        .is_some_and(|id| id != session_id)
    {
        client.respond(&id, json!({"outcome": {"outcome": "cancelled"}}));
        return Vec::new();
    }
    if method != "session/request_permission" {
        return handle_server_request(client, id, method, params);
    }
    let options: Vec<Value> = params
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !is_user_question(&options) {
        if let Some(runtime) = governed_runtime {
            return handle_governed_permission_request(
                client,
                id,
                params,
                options,
                runtime,
                request_input,
                open_questions,
                native_actions,
                event_tx,
            );
        }
        return handle_server_request(client, id, method, params);
    }
    let names: Vec<String> = options
        .iter()
        .map(|o| {
            o.get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    let question = UserInputQuestion {
        id: new_message_id(),
        header: "Agent question".into(),
        question: params
            .get("toolCall")
            .and_then(|t| t.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("The agent needs your input.")
            .to_owned(),
        options: names.clone(),
        prefill: None,
        multiline: false,
        multi_select: false,
    };
    let client = client.clone();
    let request_input = std::sync::Arc::clone(request_input);
    tokio::spawn(async move {
        let answers = (request_input)(vec![question.clone()])
            .await
            .unwrap_or_default();
        let picked = answers
            .iter()
            .find(|a| a.question_id == question.id)
            .and_then(|a| a.labels.first())
            .and_then(|label| {
                options
                    .iter()
                    .find(|o| o.get("name").and_then(Value::as_str) == Some(label.as_str()))
            })
            .and_then(|o| o.get("optionId").and_then(Value::as_str));
        match picked {
            Some(option_id) => client.respond(
                &id,
                json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
            ),
            None => client.respond(&id, json!({ "outcome": { "outcome": "cancelled" } })),
        }
    });
    Vec::new()
}

/// Where an agent that signs in from settings sends a signed-out run: the
/// provider's Accounts section, whose connect flow is the same for every agent.
fn not_signed_in(agent_name: &str) -> String {
    format!(
        "{agent_name} isn't signed in. Open Settings → Providers → {agent_name} and connect an account."
    )
}

fn is_sign_in_prompt(harness: HarnessId, line: &str) -> bool {
    harness == HarnessId::Antigravity
        && line.contains("Open the following link to authenticate the ACP server")
}

fn client_with_sign_in_prompt(
    stdin: ChildStdin,
    stdout: ChildStdout,
    harness: HarnessId,
    sign_in_prompted: &CancellationToken,
) -> (RpcClient, mpsc::Receiver<Incoming>) {
    if harness != HarnessId::Antigravity {
        return RpcClient::new(stdin, stdout);
    }
    let prompted = sign_in_prompted.clone();
    RpcClient::with_stdout_observer(stdin, stdout, Some(Box::new(move |_| prompted.cancel())))
}

async fn unless_sign_in_prompted<T>(
    work: impl std::future::Future<Output = Result<T, HarnessError>>,
    sign_in_prompted: &CancellationToken,
    agent_name: &str,
) -> Result<T, HarnessError> {
    tokio::select! {
        result = work => result,
        _ = sign_in_prompted.cancelled() => Err(HarnessError::Protocol(not_signed_in(agent_name))),
    }
}

#[cfg(not(windows))]
fn noop_browser() -> Result<String, HarnessError> {
    unix_noop_browser(
        &[Path::new("/usr/bin/true"), Path::new("/bin/true")],
        std::env::current_exe().ok().as_deref(),
    )
}

/// python's `webbrowser` splits `BROWSER` on `:` and then shell-splits each
/// entry. hosts without `true` (nixos, minimal containers) fall back to
/// zeron's own `--noop-browser` mode.
#[cfg(any(not(windows), test))]
fn unix_noop_browser(
    candidates: &[&Path],
    executable: Option<&Path>,
) -> Result<String, HarnessError> {
    if let Some(noop) = candidates.iter().find(|path| path.is_file()) {
        return Ok(format!("{} %s", noop.display()));
    }
    let executable = executable
        .and_then(Path::to_str)
        .ok_or_else(|| HarnessError::Protocol("No executable can suppress the browser".into()))?;
    if executable.contains([':', '\'', '%']) {
        return Err(HarnessError::Protocol(
            "The executable path cannot be used for browser suppression".into(),
        ));
    }
    Ok(format!("'{executable}' --noop-browser %s"))
}

#[cfg(windows)]
fn noop_browser() -> Result<String, HarnessError> {
    windows_noop_browser(&std::env::current_exe()?)
}

#[cfg(any(windows, test))]
fn windows_noop_browser(executable: &Path) -> Result<String, HarnessError> {
    let executable = executable.to_str().ok_or_else(|| {
        HarnessError::Protocol("Browser suppression requires a Unicode executable path".into())
    })?;
    if executable.contains([';', '"', '%']) {
        return Err(HarnessError::Protocol(
            "The executable path cannot be used for browser suppression".into(),
        ));
    }
    let executable = executable.replace('\\', "\\\\");
    Ok(format!("\"{executable}\" --noop-browser %s"))
}

/// `session/new`. Agents that sign in from Settings never start a browser
/// sign-in mid-chat; an auth_required answer points the user there instead.
async fn new_session(
    client: &RpcClient,
    incoming: &mut mpsc::Receiver<Incoming>,
    params: Value,
    agent_name: &str,
    signs_in_from_settings: bool,
) -> Result<Value, HarnessError> {
    match request_draining(client, incoming, "session/new", params).await {
        Err(error) if signs_in_from_settings && is_auth_required(&error) => {
            Err(HarnessError::Protocol(not_signed_in(agent_name)))
        }
        other => other,
    }
}

/// acp reserves -32000 for auth_required. JSON-RPC errors arrive as typed
/// `Provider` errors with their code; older paths still fold the code into
/// a `Protocol` message.
fn is_auth_required(error: &HarnessError) -> bool {
    match error {
        HarnessError::Provider { code, .. } => *code == Some(-32000),
        HarnessError::Protocol(message) => message.contains("(code -32000)"),
        _ => false,
    }
}

const EFFORT_SUFFIXES: [(&str, &str, ReasoningLevel); 3] = [
    ("-low", " (Low)", ReasoningLevel::Low),
    ("-medium", " (Medium)", ReasoningLevel::Medium),
    ("-high", " (High)", ReasoningLevel::High),
];

/// one picker row: either a single advertised model, or the effort variants
/// of one model with the id the agent advertises for each level.
struct EffortGroup<'a> {
    id: String,
    label: &'a str,
    variants: Vec<(ReasoningLevel, &'a str)>,
}

/// group advertised `(id, name)` choices by their display name. antigravity
/// names every effort variant "<model> (Low|Medium|High)", but its ids don't
/// always follow (a signed-in account pairs `gemini-3.1-pro-low` with
/// `gemini-pro-agent` for High), so the name is the only reliable key. A
/// group's id is a variant id minus its level suffix, falling back to the
/// first variant's id; ids come from the wire alone, so discovery and run
/// time derive the same one.
fn effort_groups<'a>(
    choices: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<EffortGroup<'a>> {
    let mut groups: Vec<EffortGroup<'a>> = Vec::new();
    for (id, name) in choices {
        let variant = EFFORT_SUFFIXES.iter().find_map(|(_, label_suffix, level)| {
            name.strip_suffix(label_suffix).map(|base| (base, *level))
        });
        let Some((base, level)) = variant else {
            groups.push(EffortGroup {
                id: id.to_owned(),
                label: name,
                variants: Vec::new(),
            });
            continue;
        };
        match groups
            .iter_mut()
            .find(|group| !group.variants.is_empty() && group.label == base)
        {
            Some(group) => group.variants.push((level, id)),
            None => groups.push(EffortGroup {
                id: String::new(),
                label: base,
                variants: vec![(level, id)],
            }),
        }
    }
    for group in groups.iter_mut().filter(|group| !group.variants.is_empty()) {
        group.id = group
            .variants
            .iter()
            .find_map(|(_, id)| {
                EFFORT_SUFFIXES
                    .iter()
                    .find_map(|(id_suffix, _, _)| id.strip_suffix(id_suffix))
            })
            .unwrap_or(group.variants[0].1)
            .to_owned();
        group.variants.sort_by_key(|(level, _)| *level);
    }
    groups
}

/// fold effort variants into one row whose ladder lists the levels offered;
/// models without a level in their name pass through.
fn group_effort_variants(models: Vec<Model>) -> Vec<Model> {
    let groups = effort_groups(models.iter().map(|m| (m.id.as_str(), m.label.as_str())));
    groups
        .iter()
        .filter_map(|group| {
            let Some((_, first_id)) = group.variants.first() else {
                return models.iter().find(|m| m.id == group.id).cloned();
            };
            let first = models.iter().find(|m| m.id == *first_id)?;
            Some(Model {
                id: group.id.clone(),
                label: group.label.to_owned(),
                // variant descriptions only restate their thinking level
                description: None,
                reasoning_levels: group.variants.iter().map(|(level, _)| *level).collect(),
                options: first.options.clone(),
                readiness: first.readiness.clone(),
            })
        })
        .collect()
}

/// the advertised variant id for a grouped model: the picked level when the
/// model offers it, else its strongest level. Ids the agent already
/// advertises (chats saved with a full variant id) pass through untouched.
fn effort_variant_id(
    session_response: &Value,
    model: &str,
    reasoning: Option<ReasoningLevel>,
) -> String {
    let choices: Vec<(&str, &str)> = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|o| o.get("category").and_then(Value::as_str) == Some("model"))
        })
        .and_then(|o| o.get("options").and_then(Value::as_array))
        .map(|choices| {
            choices
                .iter()
                .filter_map(|c| {
                    let id = c.get("value").and_then(Value::as_str)?;
                    Some((id, c.get("name").and_then(Value::as_str).unwrap_or(id)))
                })
                .collect()
        })
        .unwrap_or_default();
    if choices.iter().any(|(id, _)| *id == model) {
        return model.to_owned();
    }
    let groups = effort_groups(choices);
    let Some(group) = groups.iter().find(|group| group.id == model) else {
        return model.to_owned();
    };
    let offered = |level: ReasoningLevel| {
        group
            .variants
            .iter()
            .find(|(variant_level, _)| *variant_level == level)
            .map(|(_, id)| (*id).to_owned())
    };
    reasoning
        .and_then(offered)
        .or_else(|| {
            [
                ReasoningLevel::High,
                ReasoningLevel::Medium,
                ReasoningLevel::Low,
            ]
            .into_iter()
            .find_map(offered)
        })
        .unwrap_or_else(|| model.to_owned())
}

/// Await a setup request while draining incoming messages, so a `session/load`
/// whose replay outruns the incoming channel's capacity can't deadlock the
/// reader. Replayed `session/update`s are dropped (the doc already holds the
/// history); server requests are answered.
async fn request_draining(
    client: &RpcClient,
    incoming: &mut mpsc::Receiver<Incoming>,
    method: &'static str,
    params: Value,
) -> Result<Value, HarnessError> {
    let loading_session = matches!(method, "session/new" | "session/load");
    let requested_session = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut metadata = VecDeque::new();
    let mut handle_incoming = |inc| match inc {
        Incoming::Request { id, method, params } => {
            if method == "session/request_permission"
                && params.get("sessionId").and_then(Value::as_str) != requested_session.as_deref()
            {
                client.respond(&id, json!({"outcome": {"outcome": "cancelled"}}));
            } else {
                handle_server_request(client, id, &method, &params);
            }
        }
        Incoming::Notification { method, params }
            if loading_session
                && method == "session/update"
                && matches!(
                    params["update"]["sessionUpdate"].as_str(),
                    Some(
                        "config_option_update"
                            | "available_commands_update"
                            | "current_mode_update"
                    )
                ) =>
        {
            if metadata.len() == 32 {
                metadata.pop_front();
            }
            metadata.push_back(params);
        }
        _ => {}
    };
    let mut fut = prompt_like_request(client.clone(), method, params);
    let res = loop {
        tokio::select! {
            res = &mut fut => break res,
            inc = incoming.recv() => match inc {
                Some(inc) => handle_incoming(inc),
                None => {
                    return Err(HarnessError::Protocol(format!(
                        "{method}: agent exited during setup"
                    )));
                }
            },
        }
    };
    // Responses resolve through the pending map, not the incoming queue, so
    // replay updates the reader forwarded BEFORE the response line may still
    // sit in the buffer — flush them now or they'd leak into the live turn.
    while let Ok(inc) = incoming.try_recv() {
        handle_incoming(inc);
    }
    // Keep config refreshes even when they race the session response. They
    // are session state, not replayed transcript, and dropping them can lose
    // the only notification advertising a newly released Devin model.
    res.map(|mut response| {
        let id = response
            .get("sessionId")
            .and_then(Value::as_str)
            .or(requested_session.as_deref());
        let id = id.map(str::to_owned);
        for params in metadata {
            if params["sessionId"].as_str() != id.as_deref() {
                continue;
            }
            let update = &params["update"];
            match update["sessionUpdate"].as_str() {
                Some("config_option_update") if update["configOptions"].is_array() => {
                    response["configOptions"] = update["configOptions"].clone();
                }
                Some("available_commands_update") if update["availableCommands"].is_array() => {
                    response["availableCommands"] = update["availableCommands"].clone();
                }
                Some("current_mode_update") if update["currentModeId"].is_string() => {
                    if !response["modes"].is_object() {
                        response["modes"] = json!({});
                    }
                    response["modes"]["currentModeId"] = update["currentModeId"].clone();
                }
                _ => {}
            }
        }
        response
    })
}

fn prompt_like_request(
    client: RpcClient,
    method: &'static str,
    params: Value,
) -> BoxFuture<'static, Result<Value, HarnessError>> {
    Box::pin(async move { client.request(method, params).await })
}

/// Track tools to avoid prompting into an unowned self-continued turn.
fn track_open_tools(ev: &AgentEvent, open_tools: &mut std::collections::HashSet<String>) {
    match ev {
        AgentEvent::ToolCall { id, .. } => {
            open_tools.insert(id.clone());
        }
        AgentEvent::ToolResult { id, .. } => {
            open_tools.remove(id);
        }
        _ => {}
    }
}

/// Cursor's ACP extension methods (`https://cursor.com/docs/cli/acp`).
/// `ask_question` and `create_plan` BLOCK the agent until answered, so every
/// one of these gets a response even when zeron has nothing to do with it.
const CURSOR_CREATE_PLAN: &str = "cursor/create_plan";
const CURSOR_UPDATE_TODOS: &str = "cursor/update_todos";
#[cfg(test)]
const CURSOR_TASK: &str = "cursor/task";
#[cfg(test)]
const CURSOR_GENERATE_IMAGE: &str = "cursor/generate_image";

/// Stable chip ids so repeated todo/plan updates refresh in place, matching
/// the `acp-plan` convention in the normalizer.
const CURSOR_PLAN_CHIP: &str = "cursor-plan";
const CURSOR_TODOS_CHIP: &str = "cursor-todos";

/// The same extension methods arriving without an id: nothing to answer, and
/// only the todo-carrying ones have anything to render. The docs describe
/// todos/task/image as fire-and-forget while also giving them response
/// shapes, so both arrival styles are handled.
fn cursor_notification_events(method: &str, params: &Value) -> Vec<AgentEvent> {
    match method {
        CURSOR_UPDATE_TODOS => cursor_todo_events(params, CURSOR_TODOS_CHIP),
        CURSOR_CREATE_PLAN => cursor_todo_events(params, CURSOR_PLAN_CHIP),
        _ => Vec::new(),
    }
}

/// One `cursor/ask_question` entry: the zeron-side question plus what is
/// needed to answer it — the wire id, and the label→optionId table (zeron's
/// input bridge speaks labels, cursor expects option ids).
#[cfg(test)]
struct CursorQuestion {
    wire_id: String,
    question: UserInputQuestion,
    choices: Vec<(String, String)>,
}

#[cfg(test)]
fn cursor_questions(params: &Value) -> Vec<CursorQuestion> {
    let header = params
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Agent question");
    params
        .get("questions")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|q| {
            let wire_id = q.get("id").and_then(Value::as_str)?.to_owned();
            let choices: Vec<(String, String)> = q
                .get("options")
                .and_then(Value::as_array)
                .map(|a| a.as_slice())
                .unwrap_or_default()
                .iter()
                .filter_map(|o| {
                    let oid = o.get("id").and_then(Value::as_str)?;
                    let label = o.get("label").and_then(Value::as_str).unwrap_or(oid);
                    Some((label.to_owned(), oid.to_owned()))
                })
                .collect();
            // An option-less question has no answer zeron could send back.
            if choices.is_empty() {
                return None;
            }
            Some(CursorQuestion {
                wire_id,
                question: UserInputQuestion {
                    // Zeron-minted: cursor's ids ("q1") repeat across turns.
                    id: new_message_id(),
                    header: header.to_owned(),
                    question: q
                        .get("prompt")
                        .and_then(Value::as_str)
                        .unwrap_or("The agent needs your input.")
                        .to_owned(),
                    options: choices.iter().map(|(label, _)| label.clone()).collect(),
                    multi_select: q
                        .get("allowMultiple")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    multiline: false,
                    prefill: None,
                },
                choices,
            })
        })
        .collect()
}

/// Chosen labels → the `answered` outcome. Nothing recognisable coming back
/// (dropped resolver, unknown labels) degrades to `cancelled` so the agent
/// unblocks without zeron inventing a pick.
#[cfg(test)]
fn cursor_answer_outcome(asked: &[CursorQuestion], answers: &[UserInputAnswer]) -> Value {
    let picked: Vec<Value> = asked
        .iter()
        .filter_map(|asked| {
            let labels = &answers
                .iter()
                .find(|a| a.question_id == asked.question.id)?
                .labels;
            let ids: Vec<&str> = labels
                .iter()
                .filter_map(|label| {
                    asked
                        .choices
                        .iter()
                        .find(|(l, _)| l == label)
                        .map(|(_, oid)| oid.as_str())
                })
                .collect();
            (!ids.is_empty())
                .then(|| json!({ "questionId": asked.wire_id, "selectedOptionIds": ids }))
        })
        .collect();
    if picked.is_empty() {
        json!({ "outcome": { "outcome": "cancelled" } })
    } else {
        json!({ "outcome": { "outcome": "answered", "answers": picked } })
    }
}

/// Bounded, provider-neutral evidence attached to the nonterminal Company OS
/// receipt for one ACP turn.  Raw tool arguments/results never enter this
/// summary; the broker journal carries their digests and the receipt carries
/// only the admitted MCP names, usage counters, and scalar provider cost.
struct McpCallAuditCursor {
    path: PathBuf,
    run_id: String,
    offset: u64,
}

#[derive(serde::Deserialize)]
struct McpCallAuditRecord {
    schema: String,
    run_id: String,
    tool: String,
}

impl McpCallAuditCursor {
    fn for_runtime(runtime: Option<&GovernedRuntime>) -> Result<Option<Self>, HarnessError> {
        let Some(runtime) = runtime else {
            return Ok(None);
        };
        if matches!(runtime.grant.provider.as_str(), "openrouter" | "pi") {
            return Ok(None);
        }
        let home = std::env::var_os("HOME").ok_or_else(|| {
            HarnessError::Protocol(
                "Company OS MCP audit requires the local user home before provider launch".into(),
            )
        })?;
        let path = PathBuf::from(home)
            .join(".hsmii/company-os/runs")
            .join(format!("{}.mcp.jsonl", runtime.grant.run_id));
        Ok(Some(Self::new(path, runtime.grant.run_id.clone())))
    }

    fn new(path: PathBuf, run_id: String) -> Self {
        Self {
            path,
            run_id,
            offset: 0,
        }
    }

    fn observe(&mut self, evidence: &mut TurnReceiptEvidence) -> Result<(), HarnessError> {
        use std::io::{BufRead as _, Seek as _};

        let metadata = match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(HarnessError::Protocol(format!(
                    "Company OS MCP audit metadata failed: {error}"
                )));
            }
        };
        if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
            return Err(HarnessError::Protocol(
                "Company OS MCP audit is not a regular file".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if metadata.permissions().mode() & 0o777 != 0o600 {
                return Err(HarnessError::Protocol(
                    "Company OS MCP audit file must have mode 0600".into(),
                ));
            }
        }
        if metadata.len() < self.offset {
            return Err(HarnessError::Protocol(
                "Company OS MCP audit file was truncated".into(),
            ));
        }
        if metadata.len() - self.offset > 64 * 1024 {
            return Err(HarnessError::Protocol(
                "Company OS MCP audit turn exceeds the bounded evidence size".into(),
            ));
        }

        let mut file = std::fs::File::open(&self.path).map_err(|error| {
            HarnessError::Protocol(format!("Company OS MCP audit open failed: {error}"))
        })?;
        file.seek(std::io::SeekFrom::Start(self.offset))
            .map_err(|error| {
                HarnessError::Protocol(format!("Company OS MCP audit seek failed: {error}"))
            })?;
        let mut reader = std::io::BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader.read_line(&mut line).map_err(|error| {
                HarnessError::Protocol(format!("Company OS MCP audit read failed: {error}"))
            })?;
            if read == 0 {
                break;
            }
            if read > 1024 || !line.ends_with('\n') {
                return Err(HarnessError::Protocol(
                    "Company OS MCP audit contains an incomplete or oversized record".into(),
                ));
            }
            let record: McpCallAuditRecord =
                serde_json::from_str(line.trim_end()).map_err(|_| {
                    HarnessError::Protocol("Company OS MCP audit record is malformed".into())
                })?;
            if record.schema != "hsm.company_os.mcp_call_audit.v1"
                || record.run_id != self.run_id
                || !record.tool.starts_with("company_os_")
                || record.tool.len() > 256
                || !record
                    .tool
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            {
                return Err(HarnessError::Protocol(
                    "Company OS MCP audit record contradicts the admitted run".into(),
                ));
            }
            evidence
                .mcp_tools
                .insert(format!("company-os:{}", record.tool));
            *evidence.audited.entry(record.tool).or_default() += 1;
        }
        self.offset = reader.stream_position().map_err(|error| {
            HarnessError::Protocol(format!("Company OS MCP audit position failed: {error}"))
        })?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct TurnReceiptEvidence {
    started: Option<std::time::Instant>,
    company_calls: std::collections::BTreeMap<String, String>,
    successful_results: std::collections::BTreeSet<String>,
    audited: std::collections::BTreeMap<String, usize>,
    mcp_tools: std::collections::BTreeSet<String>,
    input_tokens: u64,
    output_tokens: u64,
    cost: Option<Value>,
    cost_usd: Option<f64>,
    /// The turn produced something the user can see (text or tool activity).
    /// A "completed" turn without it is an empty provider response and must
    /// surface as an error, never as a silent green end.
    saw_output: bool,
}

impl TurnReceiptEvidence {
    fn start() -> Self {
        Self {
            started: Some(std::time::Instant::now()),
            ..Self::default()
        }
    }

    fn verify_company_calls(&self) -> Result<(), String> {
        let mut remaining = self.audited.clone();
        for (id, name) in &self.company_calls {
            if !self.successful_results.contains(id) {
                return Err(format!("Company OS tool {name} has no successful result"));
            }
            let count = remaining.entry(name.clone()).or_default();
            if *count == 0 {
                return Err(format!("Company OS tool {name} has no matching MCP audit"));
            }
            *count -= 1;
        }
        Ok(())
    }

    fn observe_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } if !text.is_empty() => {
                self.saw_output = true;
            }
            AgentEvent::ToolResult { id, is_error, .. } => {
                self.saw_output = true;
                if *is_error {
                    self.successful_results.remove(id);
                } else {
                    self.successful_results.insert(id.clone());
                }
            }
            AgentEvent::ToolCall {
                id,
                call: ToolCall::Exec { command },
            } => {
                self.saw_output = true;
                if let Some(tool) = omp_brokered_mcp_exec_tool(command) {
                    self.company_calls.insert(id.clone(), tool);
                }
            }
            AgentEvent::ToolCall {
                call: ToolCall::Mcp { server, tool, .. },
                id,
            } => {
                self.saw_output = true;
                if desktop_control::is_company_tool(server, tool) {
                    self.company_calls.insert(id.clone(), tool.clone());
                    return;
                }
                let name = format!("{server}:{tool}");
                if name.len() <= 256 {
                    self.mcp_tools.insert(name);
                }
            }
            AgentEvent::ToolCall { .. } => {
                self.saw_output = true;
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
            } => {
                // A response can be observed once through the normal path and
                // once while draining a raced EOF; max avoids double counting.
                self.input_tokens = self.input_tokens.max(*input_tokens);
                self.output_tokens = self.output_tokens.max(*output_tokens);
            }
            _ => {}
        }
    }

    fn observe_update(&mut self, params: &Value, session_id: &str) {
        if params.get("sessionId").and_then(Value::as_str) != Some(session_id) {
            return;
        }
        let Some(update) = params.get("update") else {
            return;
        };
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("usage_update") {
            return;
        }
        let bounded_u64 = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| update.get(*key).and_then(Value::as_u64))
        };
        if let Some(input) = bounded_u64(&["inputTokens", "input_tokens"]) {
            self.input_tokens = self.input_tokens.max(input);
        }
        if let Some(output) = bounded_u64(&["outputTokens", "output_tokens"]) {
            self.output_tokens = self.output_tokens.max(output);
        }
        if let Some(cost) = update.get("cost") {
            let valid = match cost {
                Value::Object(_) => {
                    if cost.get("currency").and_then(Value::as_str) == Some("USD")
                        && let Some(amount) = cost.get("amount").and_then(Value::as_f64)
                        && amount.is_finite()
                        && amount >= 0.0
                    {
                        self.cost_usd = Some(amount);
                    }
                    false
                }
                Value::Number(_) | Value::Bool(_) => true,
                Value::String(value) => value.len() <= 128 && !value.chars().any(char::is_control),
                _ => false,
            };
            if valid {
                self.cost = Some(cost.clone());
            }
        }
    }

    fn summary(&self) -> String {
        serde_json::json!({
            "schema": "hsm.company_os.turn_receipt.v1",
            "mcp_tools": self.mcp_tools.iter().collect::<Vec<_>>(),
            "mcp_tool_count": self.mcp_tools.len(),
            "usage": {
                "input_tokens": self.input_tokens,
                "output_tokens": self.output_tokens,
            },
            "cost": self.cost,
        })
        .to_string()
    }
}
/// A mid-turn `_session/steering` call. `idleBehavior: promptRequired`
/// covers the turn-ended race: the agent hands the text back instead of
/// firing an untracked turn.
fn steering_call_future(
    client: &RpcClient,
    session_id: &str,
    text: &str,
) -> BoxFuture<'static, Result<Value, HarnessError>> {
    let params = json!({
        "sessionId": session_id,
        "prompt": [{ "type": "text", "text": text }],
        "_meta": { "steering": { "idleBehavior": "promptRequired" } },
    });
    prompt_like_request(client.clone(), "_session/steering", params)
}

/// Select `request`'s model, effort and model options on the session —
/// at its start, and again when a later message changes them. Returns the
/// session's options as they stand afterwards, which the next switch
/// compares against.
async fn select_session_config(
    client: &RpcClient,
    incoming: &mut mpsc::Receiver<Incoming>,
    rules: ConfigRules,
    session_id: &str,
    mut session_response: Value,
    request: &RunRequest,
    devin_selection: Option<devin_models::Selection>,
) -> Result<Value, HarnessError> {
    // Devin selects one advertised member of the requested model's group;
    // effort and speed baked into a saved id apply unless the run chose
    // its own.
    let mut request = request.clone();
    if rules.harness == HarnessId::Devin
        && let Some(model) = request.model.clone()
    {
        let selection = devin_selection.unwrap_or_default();
        let advertised = devin_models::wait_for_model(
            client,
            incoming,
            session_id,
            &mut session_response,
            &model,
            &selection.members,
        )
        .await?;
        request.model = Some(advertised);
        if request.reasoning.is_none() {
            request.reasoning = selection.effort;
        }
        if selection.fast && !request.model_options.contains_key("speed") {
            request
                .model_options
                .insert("speed".into(), Value::String("fast".into()));
        }
    }
    // ACP has had two model-selection surfaces. Newer config-option agents
    // use category=model below; Grok Build currently advertises only the
    // first-class `models` state and requires `session/set_model`. Other
    // ACP clients follow the same split. Unlike the best-effort auxiliary options,
    // an explicit model switch is strict: prompting with a different
    // model than the picker shows is worse than surfacing the RPC error.
    let requested_model: Option<String> = match request.model.as_deref() {
        Some(model) if rules.effort_in_model_id => Some(effort_variant_id(
            &session_response,
            model,
            request.reasoning,
        )),
        model => model.map(str::to_owned),
    };
    if rules.harness == HarnessId::Antigravity {
        validate_config_model_selection(
            &session_response,
            requested_model.as_deref(),
            &request.model_options,
        )?;
    }
    if let Some(model) = first_class_model_change(&session_response, requested_model.as_deref())? {
        request_draining(
            client,
            incoming,
            "session/set_model",
            json!({
                "sessionId": session_id,
                "modelId": model,
            }),
        )
        .await
        .map_err(|error| {
            HarnessError::Protocol(format!("agent rejected model switch to {model}: {error}"))
        })?;
        // The next switch compares against the model now current.
        if let Some(models) = session_response.get_mut("models") {
            models["currentModelId"] = Value::String(model);
        }
    }
    // Apply the run's model + effort + model options through the
    // session's advertised config options. Best-effort for effort and
    // traits: a rejected auxiliary set is logged and the agent default
    // runs.
    let efforts = (rules.effort_values)(request.reasoning, request.model.as_deref());
    let mut options_snapshot = session_response;
    let mut sets = config_option_sets_for(
        &options_snapshot,
        requested_model.as_deref(),
        &efforts,
        &request.model_options,
        rules.harness == HarnessId::Cursor,
    );
    // Devin and Cursor offer options specific to the selected model:
    // switch the model first, then choose them from what it offers.
    let deferred = matches!(rules.harness, HarnessId::Devin | HarnessId::Cursor)
        && sets
            .iter()
            .any(|(id, _)| is_model_config_option(&options_snapshot, id));
    if deferred {
        sets.retain(|(id, _)| is_model_config_option(&options_snapshot, id));
    }
    let mut pass = 0;
    loop {
        for (config_id, payload) in std::mem::take(&mut sets) {
            let mut params = serde_json::Map::new();
            params.insert("sessionId".into(), session_id.into());
            params.insert("configId".into(), config_id.clone().into());
            if let Some(payload) = payload.as_object() {
                for (k, v) in payload {
                    params.insert(k.clone(), v.clone());
                }
            }
            match request_draining(
                client,
                incoming,
                "session/set_config_option",
                Value::Object(params),
            )
            .await
            {
                Ok(response) => {
                    if let Some(options) = response.get("configOptions") {
                        options_snapshot["configOptions"] = options.clone();
                    } else if let Some(value) = payload.get("value")
                        && let Some(option) = options_snapshot["configOptions"]
                            .as_array_mut()
                            .and_then(|options| {
                                options.iter_mut().find(|o| o["id"] == config_id.as_str())
                            })
                    {
                        // The next switch compares against the value now set.
                        option["currentValue"] = value.clone();
                    }
                }
                Err(e) => {
                    if (rules.governed
                        || matches!(rules.harness, HarnessId::Antigravity | HarnessId::Devin))
                        && requested_model.is_some()
                        && is_model_config_option(&options_snapshot, &config_id)
                    {
                        return Err(HarnessError::Protocol(format!(
                            "agent rejected requested model {}: {e}",
                            requested_model.as_deref().unwrap_or_default()
                        )));
                    }
                    tracing::debug!(
                        target: "zeron_harness::acp",
                        "session/set_config_option {config_id}={payload} rejected (agent default runs): {e}"
                    );
                }
            }
        }
        pass += 1;
        if !deferred || pass > 1 {
            break;
        }
        sets = config_option_sets_for(
            &options_snapshot,
            requested_model.as_deref(),
            &efforts,
            &request.model_options,
            rules.harness == HarnessId::Cursor,
        );
        sets.retain(|(id, _)| !is_model_config_option(&options_snapshot, id));
    }
    Ok(options_snapshot)
}

/// The per-run event loop: one task multiplexing agent messages, the pending
/// turn, the steering mailbox, the interrupt token, and consumer liveness.
async fn run_session(mut session: Session) {
    let terminal_tx = session.event_tx.clone();
    let mut governed_runtime = session.governed_runtime.take();
    let termination = run_session_inner(session, governed_runtime.as_mut()).await;
    let settlement_status = if termination == "authorization_error" {
        "error"
    } else {
        termination
    };
    if let Some(runtime) = governed_runtime.as_ref()
        && let Err(error) = runtime
            .binding
            .settle_runtime_run(
                &runtime.grant,
                settlement_status,
                Some("desktop ACP session ended"),
            )
            .await
    {
        tracing::error!(
            target: "zeron_harness::acp",
            %error,
            status = termination,
            "Company OS runtime settlement failed"
        );
        // The precise renewal/refusal already reached the transcript. A
        // revoked token cannot settle a run; retain the diagnostic in logs
        // without replacing that explanation with another generic auth error.
        if termination != "authorization_error" {
            for event in terminal_settlement_failure_events(termination, &error) {
                let _ = terminal_tx.send(Ok(event)).await;
            }
        }
    }
}

fn terminal_settlement_failure_events(termination: &str, error: &str) -> Vec<AgentEvent> {
    let mut events = vec![AgentEvent::Error {
        message: format!("Company OS runtime settlement failed: {error}"),
    }];
    if termination == "success" {
        events.push(AgentEvent::Done {
            status: DoneStatus::Errored,
            result: None,
            error: Some("Company OS runtime settlement failed".to_owned()),
            session_id: None,
            error_class: None,
        });
    }
    events
}

async fn run_session_inner(
    session: Session,
    mut governed_runtime: Option<&mut GovernedRuntime>,
) -> &'static str {
    let Session {
        // Locals drop in reverse binding order: reap the child before cleanup.
        scratch: _scratch,
        mut child,
        client,
        mut incoming,
        event_tx,
        controls,
        mut request,
        harness,
        agent_name,
        prompt_complete_extension,
        preempt_steers,
        devin_selection,
        devin_catalog,
        resend_unstarted,
        prompt_stall,
        stall_hint,
        effort_in_model_id,
        auth_method,
        sessions_root,
        prompt_transform,
        effort_values,
        interrupt_grace,
        kill_grace,
        handshake_timeout,
        stderr_tail,
        governed_runtime: _,
        sign_in_prompted,
    } = session;
    let RunControls {
        realtime: _,
        execution_lease: _execution_lease,
        request_input,
        mut steering,
        interrupt,
        turn: turn_control,
    } = controls;
    let request_input = std::sync::Arc::new(request_input);
    let mut mcp_audit = match McpCallAuditCursor::for_runtime(governed_runtime.as_deref()) {
        Ok(cursor) => cursor,
        Err(error) => {
            shutdown_child(&mut child, kill_grace).await;
            let _ = event_tx
                .send(Ok(AgentEvent::Done {
                    status: DoneStatus::Errored,
                    result: None,
                    error: Some(error.to_string()),
                    session_id: None,
                    error_class: None,
                }))
                .await;
            return "error";
        }
    };

    let rules = ConfigRules {
        harness,
        governed: governed_runtime.is_some(),
        effort_in_model_id,
        effort_values,
    };
    let native_action_contract = NativeActionContract::PermissionMediated;
    // ---- handshake + session (interruptible) ------------------------------
    let setup = async {
        let init = client
            .request("initialize", initialize_params(harness))
            .await?;
        let steer_ext = steering_supported(&init);
        let init_commands = scan_available_commands(&init);

        let mcp_servers = if governed_runtime.is_some() {
            governed_mcp_servers(governed_runtime.as_deref())?
        } else {
            acp_mcp_servers(request.mcp.as_ref())
        };
        let session_params = json!({ "cwd": request.cwd, "mcpServers": mcp_servers });
        let (session_id, session_response) = if let Some(resume) = &request.resume {
            let mut load = session_params.clone();
            load["sessionId"] = Value::String(resume.clone());
            match request_draining(&client, &mut incoming, "session/load", load).await {
                Ok(resp) => (resume.clone(), resp),
                Err(e) if auth_method.is_some() && is_auth_required(&e) => {
                    return Err(HarnessError::Protocol(not_signed_in(agent_name)));
                }
                // A missing/foreign session falls back to a fresh one.
                Err(e) => {
                    tracing::debug!(
                        target: "zeron_harness::acp",
                        "session/load failed (starting fresh): {e}"
                    );
                    let _ = send(&event_tx, AgentEvent::Error {
                        message: format!("{agent_name} could not restore session {resume}; starting a new session without the previous context: {e}"),
                    }).await;
                    let new = new_session(
                        &client,
                        &mut incoming,
                        session_params.clone(),
                        agent_name,
                        auth_method.is_some(),
                    )
                    .await?;
                    (
                        new.get("sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        new,
                    )
                }
            }
        } else {
            let new = new_session(
                &client,
                &mut incoming,
                session_params,
                agent_name,
                auth_method.is_some(),
            )
            .await?;
            (
                new.get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                new,
            )
        };
        if session_id.is_empty() {
            return Err(HarnessError::Protocol(
                "session/new returned no sessionId".into(),
            ));
        }
        let session_commands = scan_available_commands(&session_response);
        let init_commands = if session_commands.is_empty() {
            init_commands
        } else {
            session_commands
        };
        let session_options = select_session_config(
            &client,
            &mut incoming,
            rules,
            &session_id,
            session_response,
            &request,
            devin_selection,
        )
        .await?;
        Ok::<(String, bool, Vec<SlashCommand>, Value), HarnessError>((
            session_id,
            steer_ext,
            init_commands,
            session_options,
        ))
    };
    let setup = unless_sign_in_prompted(setup, &sign_in_prompted, agent_name);
    let (session_id, steer_ext, init_commands, mut session_options) = tokio::select! {
        res = tokio::time::timeout(handshake_timeout, setup) => {
            let res = res.unwrap_or_else(|_| {
                // A hung handshake (agent waiting on a login it can never
                // get, a wedged adapter) used to spin "Working" forever —
                // the false "thinking for 2+ minutes then nothing" class of
                // report. Bound it and say what was reached.
                Err(HarnessError::Protocol(format!(
                    "{agent_name} did not complete the ACP handshake within {}s \
                     (the agent may be waiting for a login — try running it once \
                     in a terminal)",
                    handshake_timeout.as_secs()
                )))
            });
            match res {
                Ok(v) => v,
                Err(e) => {
                    // A child that dies before the handshake used to surface only
                    // the RPC-side symptom ("transport closed") — its exit status
                    // and stderr, both already in hand, were dropped, leaving
                    // startup crashes undiagnosable (user report). When the child
                    // is already gone, give the reader task a beat to drain the
                    // pipe, then append the crash text; the Done carrying it is
                    // journaled, so the cause survives for later inspection. A
                    // still-live child (the timeout) contributes its stderr tail.
                    let error = match child.try_wait() {
                        Ok(Some(status)) => {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            format!(
                                "{e}; {}",
                                crate::crash_message(agent_name, Some(status), &stderr_tail)
                            )
                        }
                        _ => match stderr_tail.snapshot() {
                            Some(tail) => format!("{e}; stderr: {tail}"),
                            None => e.to_string(),
                        },
                    };
                    tracing::warn!(target: "zeron_harness::acp", %error, "agent setup failed");
                    let _ = event_tx
                        .send(Ok(AgentEvent::Done {
                            status: DoneStatus::Errored,
                            result: None,
                            error: Some(error),
                            session_id: None,
                            error_class: None,
                        }))
                        .await;
                    child.shutdown(kill_grace).await;
                    return "error";
                }
            }
        },
        _ = interrupt.cancelled() => {
            let _ = event_tx
                .send(Ok(AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: None,
                    error_class: None,
                }))
                .await;
            child.shutdown(kill_grace).await;
            return "cancelled";
        }
    };

    let mut assistant_message_id = new_message_id();
    if !send(
        &event_tx,
        AgentEvent::SessionStarted {
            harness,
            model: request.model.clone().unwrap_or_default(),
            tools: Vec::new(),
            cwd: request.cwd.clone(),
            session_id: session_id.clone(),
            assistant_message_id: assistant_message_id.clone(),
        },
    )
    .await
    {
        child.shutdown(kill_grace).await;
        return "error";
    }
    if !init_commands.is_empty()
        && !send(
            &event_tx,
            AgentEvent::AvailableCommands {
                commands: init_commands,
            },
        )
        .await
    {
        child.shutdown(kill_grace).await;
        return "error";
    }

    // Subagent correlation + transcript tails: Devin carries nested updates
    // on ACP itself; everything else gets the Grok tracker (inert without
    // Grok's subagent lifecycle extension).
    let mut subagents = if harness == HarnessId::Devin {
        SubagentObserver::Devin(DevinTracker::default())
    } else {
        SubagentObserver::Grok(SubagentTracker::new(
            session_id.clone(),
            event_tx.clone(),
            sessions_root,
        ))
    };

    // ---- main loop --------------------------------------------------------
    // Prompt-completion settlement state (the prompt-complete extension):
    // one prompt is outstanding at a time, identified by `current_prompt_id`;
    // settled ids are remembered so a STALE `prompt_complete` (a late replay
    // of an already-settled prompt) can never settle a newer turn.
    let mut prompt_seq: u64 = 1;
    let mut current_prompt_id = prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
    let mut completed_prompts: VecDeque<String> = VecDeque::new();
    // `ZERON_ACP_PROMPT_STALL_MS` overrides the spec's bound; 0 disables.
    let prompt_stall: Option<Duration> = match std::env::var("ZERON_ACP_PROMPT_STALL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        Some(0) => None,
        Some(ms) => Some(Duration::from_millis(ms)),
        None => prompt_stall,
    };
    let mut prompt_stall_deadline: Option<tokio::time::Instant> =
        prompt_stall.map(|d| tokio::time::Instant::now() + d);
    // The text of the prompt in flight (re-sent by a preempt when the agent
    // drops an unstarted cancelled prompt).
    let mut current_prompt_text = prompt_transform(request.reasoning, &request.prompt);
    if let Err(termination) = ensure_current_runtime(
        governed_runtime.as_deref_mut(),
        &event_tx,
        &session_id,
        &interrupt,
    )
    .await
    {
        child.shutdown(kill_grace).await;
        return termination;
    }
    let mut turn: Option<BoxFuture<'static, Result<Value, HarnessError>>> = Some({
        prompt_turn(
            client.clone(),
            session_id.clone(),
            current_prompt_text.clone(),
            current_prompt_id.clone(),
        )
    });
    // Steers waiting for the turn boundary (agents without the extension, or
    // extension steers that lost the turn-end race).
    let mut queued_steers: VecDeque<String> = VecDeque::new();
    // The in-flight `_session/steering` call (text + response future), plus
    // followers awaiting their turn. Polled from the main select so the loop
    // keeps draining `incoming` while the agent responds — awaiting inline
    // deadlocks against a full incoming channel when the agent floods
    // updates (the reader blocks on the channel and never parses the
    // steering response).
    let mut steering_call: Option<(String, BoxFuture<'static, Result<Value, HarnessError>>)> = None;
    let mut steer_backlog: VecDeque<String> = VecDeque::new();
    let mut steering_open = true;
    // Immediate steering for agents without a mid-turn steering extension:
    // a steer cancels the current generation (never a running tool — it
    // waits for open tools to finish) and the cancelled turn continues as the
    // steer's prompt in the same session, the way Codex `turn/steer` behaves.
    let mut preempt_pending = false;
    let mut preempt_sent = false;
    // The prompt (`prompt_seq`) that last showed progress (text, thought,
    // tool or plan). Pi and Devin keep a prompt cancelled before that in
    // their history; Grok drops it, so its preempt re-sends the text.
    let mut progress_seq: u64 = 0;
    let mut interrupted = false;
    let mut governed_receipt_failed = false;
    let mut governed_turn_sequence = 0_u64;
    let mut interrupt_sent = false;
    // A turn stop (`TurnControl::stop_turn`) in flight: `session/cancel`
    // ends the prompt and the session stays up for the next one.
    let mut stopping = false;
    let mut turn_status = None;
    let mut done_after_interrupt = false;
    let mut escalation_target = None;
    let mut escalation_deadline = None;
    let mut escalation_signal = Signal::Term;
    // Starved-turn recovery (2026-08-12 stuck-Working incident): a
    // `session/prompt` sent while the agent runs a SELF-CONTINUED turn (a
    // background-task re-invocation no prompt started) starves —
    // claude-agent-acp does not track turns it did not start, so the merged
    // turn's result is never attributed to the pending prompt (reproduced
    // against 0.66.0; the prompt's TEXT still reaches the model, queued by
    // the CLI). The tell is protocol evidence, not timing: a steering call
    // answered `promptRequired`/`noRunningTurn` while OUR prompt is
    // outstanding means the adapter has no turn that could ever settle it.
    // A short grace covers the true turn-end race (its response lands within
    // milliseconds); past it, the dead prompt is closed out with a Done and
    // the queued steer is promoted to a fresh turn.
    const STARVE_GRACE: Duration = Duration::from_secs(2);
    let mut starve_deadline: Option<tokio::time::Instant> = None;
    // BLANKET dropped-reply settle, adapter-agnostic: any ACP agent whose
    // prompt response goes missing must not strand the turn. Signals that
    // exist in core ACP stand in for the adapter-specific cost frame: once
    // the turn has streamed content, every tool call it opened has resolved,
    // no permission/question round-trip is pending, and the stream has been
    // quiet past the window, the turn is settled through the same recovery
    // arm. A false settle is only PARTLY recoverable: the engine folds any
    // later output as a self-continued segment and re-arms Working, but the
    // turn is orphaned — the real response resolves a closed channel, no
    // Done ever comes, and the session strands Working until the engine's
    // quiesce watchdog parks it.
    //
    // Claude is EXEMPT, even from the env knob: claude-agent-acp forwards
    // no thinking traffic, so a long silent reasoning stretch in exactly
    // the "looks finished" state (content streamed, every tool resolved)
    // is indistinguishable from a dropped reply — 30s of quiet falsely
    // settled live turns mid-thought (2026-08-13), producing both a
    // premature Done and the stuck-Working orphan above. Claude's
    // genuinely dropped replies already settle deterministically (the
    // cost-frame hint above, `noRunningTurn` steering evidence); the
    // engine watchdog backstops anything left.
    // `ZERON_ACP_QUIET_SETTLE_MS` overrides; 0 disables.
    // Silence is not a turn boundary. The retired env knob is intentionally
    // ignored: a slow model may pause after text, tools, or usage and still
    // own the outstanding ACP prompt.
    let mut last_update_at = tokio::time::Instant::now();
    let mut open_tools: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut turn_receipt = TurnReceiptEvidence::start();
    let open_questions = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let native_actions: NativeActionLedger =
        std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    // PREVENTION, ahead of all the recovery above: never send a
    // `session/prompt` into a session that is visibly mid SELF-CONTINUED
    // turn — that prompt's reply is what the adapter drops (the verified
    // starve). Visibly busy = an open tool call, or stream traffic within
    // BUSY_RECENT, with no prompt of ours outstanding. The discipline is
    // Zed's, verified against the real adapter: `session/cancel` the
    // unowned turn, give it CANCEL_FLUSH to die and drain, then prompt.
    // This makes the interactive path starve-free; the settle layers below
    // remain for the notification race a client cannot see coming.
    const BUSY_RECENT: Duration = Duration::from_secs(3);
    const CANCEL_FLUSH: Duration = Duration::from_secs(2);
    let mut cancel_flush_deadline: Option<tokio::time::Instant> = None;
    // When our last prompt settled. Only traffic arriving past it (and past
    // the settled turn's own trailing frames) is an unowned turn: counting
    // the tail of our own turn as "busy" cancelled an idle session for every
    // prompt sent within BUSY_RECENT of the last one — and an idle-session
    // cancel is not harmless (Hermes 0.20 fails the next prompt with an
    // internal error).
    const OWN_TAIL: Duration = Duration::from_millis(500);
    let mut prompt_settled_at: Option<tokio::time::Instant> = None;
    // Messages that change the model, effort or options: the session takes a
    // change only between turns, so one sent mid-turn waits here — and the
    // messages after it in the mailbox wait behind it — until the session is
    // quiet. `released` hands the next one to the steering branch.
    let mut deferred: VecDeque<crate::SteerMessage> = VecDeque::new();
    let mut released: Option<crate::SteerMessage> = None;
    macro_rules! quiet {
        () => {
            turn.is_none()
                && cancel_flush_deadline.is_none()
                && queued_steers.is_empty()
                && steering_call.is_none()
                && steer_backlog.is_empty()
                && open_tools.is_empty()
                && !(last_update_at.elapsed() < BUSY_RECENT
                    && prompt_settled_at.is_none_or(|settled| last_update_at > settled + OWN_TAIL))
        };
    }

    let mut child_exit = None;
    let mut exit_drain_deadline = None;
    let mut authorization_termination = None;
    'main: loop {
        if let Some(runtime) = governed_runtime.as_deref_mut() {
            runtime.start_renewal_if_due();
        }
        let renewal_pending = governed_runtime
            .as_deref()
            .is_some_and(|runtime| runtime.renewal.is_some());
        let authority_expiry = governed_runtime
            .as_deref()
            .filter(|runtime| runtime.grant_file.is_some())
            .map(|runtime| {
                tokio::time::Instant::now()
                    + Duration::from_secs(
                        runtime
                            .grant
                            .expires_at_unix
                            .saturating_sub(runtime_epoch().unwrap_or(i64::MAX))
                            .max(0) as u64,
                    )
            });
        let renewal_deadline = governed_runtime
            .as_deref()
            .and_then(GovernedRuntime::renewal_deadline);
        tokio::select! {
            result = async {
                governed_runtime.as_deref_mut().expect("guarded runtime").renewal.as_mut().expect("guarded renewal").get_mut().expect("exclusively owned renewal").await
            }, if renewal_pending => {
                if let Err(error) = governed_runtime.as_deref_mut().expect("guarded runtime").finish_renewal(result) {
                    runtime_renewal_error(&event_tx, &session_id, error).await;
                    authorization_termination = Some("authorization_error");
                    turn_status = Some(DoneStatus::Errored);
                    break 'main;
                }
            },
            _ = async {
                match authority_expiry {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                runtime_renewal_error(&event_tx, &session_id, "Company OS run authority expired while renewal was unavailable; reconnect when Company OS is available".into()).await;
                authorization_termination = Some("authorization_error");
                turn_status = Some(DoneStatus::Errored);
                break 'main;
            },
            _ = async {
                match renewal_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => continue 'main,
            _ = sign_in_prompted.cancelled() => {
                if !interrupted && turn_status.is_none() {
                    turn_status = Some(DoneStatus::Errored);
                    let _ = send(&event_tx, AgentEvent::Done {
                        status: DoneStatus::Errored,
                        result: None,
                        error: Some(not_signed_in(agent_name)),
                        session_id: Some(session_id.clone()),
                        error_class: None,
                    }).await;
                }
                break 'main;
            },
            status = child.wait(), if child_exit.is_none() => {
                escalation_deadline = None;
                child_exit = Some(status.ok());
                child.request_group_shutdown();
                // Descendants can hold stdout open after an adapter crash.
                // Drain already-written frames, but never wait on them forever.
                exit_drain_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(200));
            },
            _ = tokio::time::sleep_until(exit_drain_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if exit_drain_deadline.is_some() => break 'main,

            res = async { turn.as_mut().expect("guarded by if").await }, if turn.is_some() => {
                turn = None;
                if res.is_err() && client.is_closed() {
                    break 'main;
                }
                prompt_settled_at = Some(tokio::time::Instant::now());
                // The settled prompt's tool calls are over with it; a tool
                // still reported open would read as an unowned turn.
                open_tools.clear();
                starve_deadline = None;
                prompt_stall_deadline = None;
                if let Some(id) = current_prompt_id.take() {
                    completed_prompts.push_back(id);
                    while completed_prompts.len() > 32 {
                        completed_prompts.pop_front();
                    }
                }
                // Settle an in-flight `_session/steering` call BEFORE closing
                // the turn: its response rides the same stdout as the prompt
                // response, so by now it is (nearly always) already parsed —
                // the select just hadn't polled it yet. Deciding it here keeps
                // the ordering deterministic: an injection that landed in this
                // turn emits its Steered boundary now, ahead of the drained
                // tail and the Done (a Steered AFTER Done re-armed the
                // consumer with no next turn — the stranded-Working bug); a
                // rejected/unsettled call redelivers as the next turn. The
                // timeout guards the flooded-incoming edge (reader blocked on
                // a full channel never parses the response): past it the call
                // is abandoned and the steer redelivered.
                if let Some((text, mut fut)) = steering_call.take() {
                    let outcome = match tokio::time::timeout(
                        Duration::from_millis(1000),
                        &mut fut,
                    )
                    .await
                    {
                        Ok(Ok(resp)) => resp
                            .get("outcome")
                            .and_then(Value::as_str)
                            .unwrap_or("injected")
                            .to_owned(),
                        Ok(Err(_)) | Err(_) => "promptRequired".to_owned(),
                    };
                    if interrupted || stopping {
                        // Winding down; abandoned like any queued steer.
                    } else if outcome != "promptRequired" {
                        let (prev, next) = rotate(&mut assistant_message_id);
                        if !send(
                            &event_tx,
                            AgentEvent::Steered {
                                assistant_message_id: Some(prev),
                                next_assistant_message_id: Some(next),
                            },
                        )
                        .await
                        {
                            break 'main;
                        }
                    } else {
                        queued_steers.push_back(text);
                    }
                    // Followers waiting on the settled call have no live turn
                    // to inject into anymore: boundary delivery.
                    while let Some(next_text) = steer_backlog.pop_front() {
                        queued_steers.push_back(next_text);
                    }
                }
                // Updates streamed before the prompt response are already
                // queued in stdout order — fold them into the turn before
                // closing it (responses bypass the incoming queue).
                let mut consumer_gone = false;
                while let Ok(inc) = incoming.try_recv() {
                    match inc {
                        Incoming::Notification { method, params } => {
                            if let Err(error) = settle_authorized_native_action(
                                governed_runtime.as_deref(),
                                native_action_contract,
                                &native_actions,
                                &method,
                                &params,
                            )
                            .await
                            {
                                let _ = send(
                                    &event_tx,
                                    AgentEvent::Error {
                                        message: format!(
                                            "Company OS native action settlement failed: {error}"
                                        ),
                                    },
                                )
                                .await;
                                consumer_gone = true;
                                break;
                            }
                            turn_receipt.observe_update(&params, &session_id);
                            let events = if method == "session/update"
                                || method == "_x.ai/session_notification"
                            {
                                session_update_events(
                                    &method,
                                    &params,
                                    &session_id,
                                    harness,
                                    &mut subagents,
                                )
                            } else {
                                cursor_notification_events(&method, &params)
                            };
                            for ev in events {
                                turn_receipt.observe_event(&ev);
                                if !send(&event_tx, ev).await {
                                    consumer_gone = true;
                                    break;
                                }
                            }
                        }
                        Incoming::Request { id, method, params } => {
                            for ev in handle_server_request_live(
                                &client,
                                id,
                                &method,
                                &params,
                                &request_input,
                                &open_questions,
                                governed_runtime.as_deref(),
                                &native_actions,
                                &event_tx,
                                &session_id,
                            ) {
                                if !send(&event_tx, ev).await {
                                    consumer_gone = true;
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                    if consumer_gone {
                        break;
                    }
                }
                if consumer_gone {
                    break 'main;
                }
                let (prev, _next) = rotate(&mut assistant_message_id);
                if !send(
                    &event_tx,
                    AgentEvent::AssistantMessageCompleted { assistant_message_id: prev },
                )
                .await
                {
                    break 'main;
                }
                // Per-turn token usage, when the adapter settles the prompt
                // with it (claude-agent-acp and codex-acp both do).
                if let Some(usage) = usage_from_response(&res) {
                    turn_receipt.observe_event(&usage);
                    if !send(&event_tx, usage).await {
                        break 'main;
                    }
                }
                // A steer preempted this turn: the session lives on and the
                // steers continue it below, so there is no turn end to report.
                let stopped = std::mem::take(&mut stopping);
                let preempted = std::mem::take(&mut preempt_sent)
                    && !interrupted
                    && !stopped
                    && res.is_ok()
                    && !queued_steers.is_empty();
                preempt_pending = false;
                if !preempted {
                    let (status, mut error, error_class) = stop_outcome(
                        &res,
                        interrupted,
                        turn_receipt.saw_output,
                        governed_runtime.is_some(),
                    );
                    if !interrupted
                        && auth_method.is_some()
                        && res.as_ref().is_err_and(is_auth_required)
                    {
                        error = Some(not_signed_in(agent_name));
                    }
                    let (status, error, receipt_failed) = governed_turn_outcome(
                        governed_runtime.as_deref(),
                        status,
                        error,
                        &mut governed_turn_sequence,
                        &turn_receipt,
                        mcp_audit.as_mut(),
                        Some(&native_actions),
                    )
                    .await;
                    governed_receipt_failed |= receipt_failed;
                    turn_status = Some(status);
                    if interrupted {
                        done_after_interrupt = true;
                    }

                    if !send(
                        &event_tx,
                        AgentEvent::Done {
                            status,
                            result: None,
                            error,
                            session_id: Some(session_id.clone()),
                            error_class,
                        },
                    )
                    .await
                    {
                        break 'main;
                    }
                    if receipt_failed || interrupted || (res.is_err() && !stopped) {
                        break 'main;
                    }
                }
                // Persistent session: queued steers become the next prompt —
                // all of them at once, each confirmed by its own Steered
                // boundary; otherwise stay alive for the mailbox — the caller
                // owns teardown (mirrors the codex harness).
                if !queued_steers.is_empty() {
                    let mut texts = Vec::with_capacity(queued_steers.len() + 1);
                    if preempted && resend_unstarted && progress_seq != prompt_seq {
                        texts.push(std::mem::take(&mut current_prompt_text));
                    }
                    while let Some(text) = queued_steers.pop_front() {
                        let (prev, next) = rotate(&mut assistant_message_id);
                        if !send(
                            &event_tx,
                            AgentEvent::Steered {
                                assistant_message_id: Some(prev),
                                next_assistant_message_id: Some(next),
                            },
                        )
                        .await
                        {
                            break 'main;
                        }
                        texts.push(text);
                    }
                    turn_status = None;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::start();
                    last_update_at = tokio::time::Instant::now();
                    prompt_seq += 1;
                    current_prompt_id =
                        prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
                    prompt_stall_deadline =
                        prompt_stall.map(|d| tokio::time::Instant::now() + d);
                    current_prompt_text = texts.join("\n\n");
                    if let Err(termination) = ensure_current_runtime(governed_runtime.as_deref_mut(), &event_tx, &session_id, &interrupt).await {
                        authorization_termination = Some(termination);
                        turn_status = Some(DoneStatus::Errored);
                        break 'main;
                    }
                    turn = Some(prompt_turn(
                        client.clone(),
                        session_id.clone(),
                        current_prompt_text.clone(),
                        current_prompt_id.clone(),
                    ));
                } else if !steering_open {
                    break 'main;
                }
            },

            inc = incoming.recv() => match inc {
                Some(Incoming::Notification { method, params }) => {
                    if params.get("sessionId").and_then(Value::as_str).is_some_and(|id| id != session_id) {
                        continue;
                    }
                    if let Err(error) = settle_authorized_native_action(
                        governed_runtime.as_deref(),
                        native_action_contract,
                        &native_actions,
                        &method,
                        &params,
                    )
                    .await
                    {
                        let _ = send(
                            &event_tx,
                            AgentEvent::Error {
                                message: format!(
                                    "Company OS native action settlement failed: {error}"
                                ),
                            },
                        )
                        .await;
                        governed_receipt_failed = true;
                        break 'main;
                    }
                    last_update_at = tokio::time::Instant::now();
                    turn_receipt.observe_update(&params, &session_id);
                    let boilerplate = method == "session/update"
                        && matches!(
                            params
                                .get("update")
                                .and_then(|u| u.get("sessionUpdate"))
                                .and_then(Value::as_str),
                            Some("available_commands_update")
                                | Some("config_option_update")
                                | Some("current_mode_update")
                        );
                    if !boilerplate {
                        prompt_stall_deadline = None;
                    }
                    if method == "session/update" {
                        match params
                            .get("update")
                            .and_then(|u| u.get("sessionUpdate"))
                            .and_then(Value::as_str)
                        {
                            Some("agent_message_chunk")
                            | Some("agent_thought_chunk")
                            | Some("tool_call")
                            | Some("tool_call_update")
                            | Some("plan") => progress_seq = prompt_seq,
                            _ => {}
                        }
                    }
                    // `_x.ai/session/prompt_complete` — the AUTHORITATIVE
                    // turn end for agents advertising it (grok): the
                    // `session/prompt` RPC can hang after the turn really
                    // finished. Settle through the SAME response arm by
                    // swapping the in-flight future for the synthesized
                    // response; the abandoned RPC future drains in the
                    // background and its late result is discarded. Guards:
                    // session match, an outstanding prompt, and an exact
                    // prompt-id match (a stale replay of an already-settled
                    // prompt must never settle a newer turn; grok echoes the
                    // `_meta.promptId` we mint — verified live, 1.0.4).
                    if prompt_complete_extension
                        && method == "_x.ai/session/prompt_complete"
                        && !interrupted
                        && turn.is_some()
                        && params.get("sessionId").and_then(Value::as_str)
                            == Some(session_id.as_str())
                    {
                        let pid = params
                            .get("promptId")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let stale = pid.as_deref().is_some_and(|p| {
                            completed_prompts.iter().any(|c| c == p)
                        }) || (pid.is_some() && pid != current_prompt_id);
                        if !stale {
                            let stop = params
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .unwrap_or("end_turn")
                                .to_owned();
                            if let Some(old) = turn.take() {
                                tokio::spawn(async move {
                                    let _ = old.await;
                                });
                            }
                            turn = Some(Box::pin(async move {
                                Ok(json!({ "stopReason": stop }))
                            }));
                        }
                    }
                    // Other notifications (other sessions, agent noise) are
                    // tolerated by design.
                    // `_x.ai/session_notification` is grok's extension channel:
                    // the subagent lifecycle the tracker binds and tails.
                    let mut events = if method == "session/update"
                        || method == "_x.ai/session_notification"
                    {
                        session_update_events(&method, &params, &session_id, harness, &mut subagents)
                    } else if method == "_session/turn_ended" {
                        // Autonomous turn-end (claude-agent-acp extension,
                        // `_`-prefixed like `_session/steering`): a turn the
                        // agent started on its own — a background-task wake —
                        // has no `session/prompt` to settle, so its SDK-side
                        // turn-end previously vanished at the adapter and the
                        // engine's quiesce watchdog was the only settle path
                        // (≤2min of phantom Working per notification, user
                        // report 2026-08-13). Gated to BETWEEN prompts: a
                        // live turn settles through its own response.
                        if turn.is_none()
                            && !interrupted
                            && params.get("sessionId").and_then(Value::as_str)
                                == Some(session_id.as_str())
                        {
                            vec![AgentEvent::Done {
                                status: DoneStatus::Completed,
                                result: None,
                                error: None,
                                session_id: Some(session_id.clone()),
                                error_class: None,
                            }]
                        } else {
                            Vec::new()
                        }
                    } else {
                        cursor_notification_events(&method, &params)
                    };
                    for ev in &mut events {
                        if let AgentEvent::Done { status, error, .. } = ev
                            && *status == DoneStatus::Completed
                        {
                            let (checked_status, checked_error, receipt_failed) =
                                governed_turn_outcome(
                                    governed_runtime.as_deref(),
                                    *status,
                                    error.take(),
                                    &mut governed_turn_sequence,
                                    &turn_receipt,
                                    mcp_audit.as_mut(),
                                    Some(&native_actions),
                                )
                                .await;
                            turn_status = Some(checked_status);
                            *status = checked_status;
                            *error = checked_error;
                            governed_receipt_failed |= receipt_failed;
                        }
                    }
                    for ev in events {
                        turn_receipt.observe_event(&ev);
                        track_open_tools(&ev, &mut open_tools);
                        if !send(&event_tx, ev).await {
                            break 'main;
                        }
                    }
                    if governed_receipt_failed {
                        break 'main;
                    }
                    // A waiting steer preempts once no tool is open and the
                    // agent is generating again.
                    if preempt_pending
                        && !preempt_sent
                        && turn.is_some()
                        && open_tools.is_empty()
                    {
                        client.notify("session/cancel", Some(json!({ "sessionId": session_id })));
                        preempt_sent = true;
                    }
                }
                Some(Incoming::Request { id, method, params }) => {
                    prompt_stall_deadline = None;
                    for ev in handle_server_request_live(
                        &client,
                        id,
                        &method,
                        &params,
                        &request_input,
                        &open_questions,
                        governed_runtime.as_deref(),
                        &native_actions,
                        &event_tx,
                        &session_id,
                    ) {
                        if !send(&event_tx, ev).await {
                            break 'main;
                        }
                    }
                }
                Some(Incoming::Eof) | None => {
                    // The turn ends via a request RESPONSE, which races EOF
                    // through a different channel than notifications: an agent
                    // exiting right after its final response must read as a
                    // clean finish, not a crash. The response (if any) is
                    // already resolved by the reader before it sends Eof.
                    // Only a RESOLVED response is a clean finish; a request
                    // failed by the reader's EOF cleanup falls through to the
                    // crash-message bookkeeping below (stderr tail intact).
                    if let Some(mut fut) = turn.take()
                        && let Ok(res @ Ok(_)) =
                            tokio::time::timeout(Duration::from_millis(50), &mut fut).await
                    {
                        let (prev, _next) = rotate(&mut assistant_message_id);
                        let _ = send(
                            &event_tx,
                            AgentEvent::AssistantMessageCompleted { assistant_message_id: prev },
                        )
                        .await;
                        if let Some(usage) = usage_from_response(&res) {
                            turn_receipt.observe_event(&usage);
                            let _ = send(&event_tx, usage).await;
                        }
                        let (status, error, error_class) = stop_outcome(
                            &res,
                            interrupted,
                            turn_receipt.saw_output,
                            governed_runtime.is_some(),
                        );
                        let (status, error, receipt_failed) = governed_turn_outcome(
                            governed_runtime.as_deref(),
                            status,
                            error,
                            &mut governed_turn_sequence,
                            &turn_receipt,
                            mcp_audit.as_mut(),
                            Some(&native_actions),
                        )
                        .await;
                        governed_receipt_failed |= receipt_failed;
                        turn_status = Some(status);
                        if interrupted {
                            done_after_interrupt = true;
                        }
                        let _ = send(
                            &event_tx,
                            AgentEvent::Done {
                                status,
                                result: None,
                                error,
                                session_id: Some(session_id.clone()),
                                error_class,
                            },
                        )
                        .await;
                    }
                    break 'main;
                }
            },

            res = async { steering_call.as_mut().expect("guarded by if").1.as_mut().await },
                if steering_call.is_some() =>
            {
                let (text, _) = steering_call.take().expect("guarded by if");
                let outcome = match &res {
                    Ok(resp) => resp
                        .get("outcome")
                        .and_then(Value::as_str)
                        .unwrap_or("injected")
                        .to_owned(),
                    Err(e) => {
                        tracing::debug!(
                            target: "zeron_harness::acp",
                            "_session/steering failed (redelivering): {e}"
                        );
                        // Failed calls redeliver like a lost turn-end race.
                        "promptRequired".to_owned()
                    }
                };
                if interrupted || stopping {
                    // The run is winding down, or its turn stopping: the
                    // steer is abandoned like any queued steer.
                } else if outcome != "promptRequired" {
                    // Injected into a live turn → a Steered boundary. But if
                    // the turn ended while the call was in flight, the
                    // injection was consumed by THAT turn — its output
                    // already streamed and the turn's Done already closed the
                    // segment. Emitting Steered after that Done re-armed the
                    // consumer (parked session → Working) with no next turn
                    // and no Done ever coming — the stranded-Working /
                    // eternal-timer bug. Post-turn: nothing left to do.
                    if turn.is_some() {
                        // The injection proves the turn is LIVE: any settle
                        // deadline armed by an earlier noRunningTurn reply
                        // is no longer valid.
                        starve_deadline = None;
                        // Pre-injection updates can still sit in `incoming`
                        // (responses bypass that queue): drain them into the
                        // CURRENT segment first, or text the agent streamed
                        // before the injection landed folds after the split —
                        // the transcript attributes it to the reply-to-steer.
                        let mut consumer_gone = false;
                        while let Ok(inc) = incoming.try_recv() {
                            match inc {
                                Incoming::Notification { method, params } => {
                                    let events = if method == "session/update"
                                        || method == "_x.ai/session_notification"
                                    {
                                        session_update_events(&method, &params, &session_id, harness, &mut subagents)
                                    } else {
                                        cursor_notification_events(&method, &params)
                                    };
                                    for ev in events {
                                        if !send(&event_tx, ev).await {
                                            consumer_gone = true;
                                            break;
                                        }
                                    }
                                }
                                Incoming::Request { id, method, params } => {
                                    for ev in handle_server_request_live(
                                        &client,
                                        id,
                                        &method,
                                        &params,
                                        &request_input,
                                        &open_questions,
                                        governed_runtime.as_deref(),
                                        &native_actions,
                                        &event_tx,
                                        &session_id,
                                    ) {
                                        if !send(&event_tx, ev).await {
                                            consumer_gone = true;
                                            break;
                                        }
                                    }
                                }
                                _ => {}
                            }
                            if consumer_gone {
                                break;
                            }
                        }
                        if consumer_gone {
                            break 'main;
                        }
                        let (prev, next) = rotate(&mut assistant_message_id);
                        if !send(
                            &event_tx,
                            AgentEvent::Steered {
                                assistant_message_id: Some(prev),
                                next_assistant_message_id: Some(next),
                            },
                        )
                        .await
                        {
                            break 'main;
                        }
                    }
                } else if turn.is_some() {
                    // Raced the turn end: redeliver at the boundary the
                    // loop is about to hit. `noRunningTurn` is stronger —
                    // the adapter says nothing is running while our prompt
                    // is still outstanding: the starved-turn signature. Arm
                    // the grace deadline; if the prompt's response does not
                    // land first, the recovery arm below settles the dead
                    // turn and promotes this steer.
                    if res
                        .as_ref()
                        .ok()
                        .and_then(|r| r.get("reason"))
                        .and_then(Value::as_str)
                        == Some("noRunningTurn")
                    {
                        tracing::warn!(
                            target: "zeron_harness::acp",
                            "steering answered noRunningTurn with a prompt \
                             outstanding; arming starved-turn recovery"
                        );
                        starve_deadline =
                            Some(tokio::time::Instant::now() + STARVE_GRACE);
                    }
                    queued_steers.push_back(text);
                } else {
                    // The turn ended while the call was in flight and its
                    // boundary already passed — the steer becomes the next
                    // turn directly.
                    let (prev, next) = rotate(&mut assistant_message_id);
                    if !send(
                        &event_tx,
                        AgentEvent::Steered {
                            assistant_message_id: Some(prev),
                            next_assistant_message_id: Some(next),
                        },
                    )
                    .await
                    {
                        break 'main;
                    }
                    turn_status = None;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::start();
                    last_update_at = tokio::time::Instant::now();
                    prompt_seq += 1;
                    current_prompt_id =
                        prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
                    prompt_stall_deadline =
                        prompt_stall.map(|d| tokio::time::Instant::now() + d);
                    current_prompt_text = text.clone();
                    if let Err(termination) = ensure_current_runtime(governed_runtime.as_deref_mut(), &event_tx, &session_id, &interrupt).await {
                        authorization_termination = Some(termination);
                        turn_status = Some(DoneStatus::Errored);
                        break 'main;
                    }
                    turn = Some(prompt_turn(
                        client.clone(),
                        session_id.clone(),
                        text,
                        current_prompt_id.clone(),
                    ));
                }
                while let Some(next_text) = steer_backlog.pop_front() {
                    if turn.is_some() && !interrupted {
                        let fut = steering_call_future(&client, &session_id, &next_text);
                        steering_call = Some((next_text, fut));
                        break;
                    }
                    // No live turn to inject into: boundary delivery.
                    queued_steers.push_back(next_text);
                }
            },

            // Busy-session cancel flushed (see BUSY_RECENT/CANCEL_FLUSH
            // above): the unowned self-continued turn had its cancel and a
            // drain window; the queued steer becomes a fresh prompt on a
            // now-idle agent.
            _ = tokio::time::sleep_until(
                cancel_flush_deadline.unwrap_or_else(tokio::time::Instant::now)
            ), if cancel_flush_deadline.is_some() && !interrupted => {
                cancel_flush_deadline = None;
                if turn.is_none()
                    && let Some(text) = queued_steers.pop_front()
                {
                    let (prev, next) = rotate(&mut assistant_message_id);
                    if !send(
                        &event_tx,
                        AgentEvent::Steered {
                            assistant_message_id: Some(prev),
                            next_assistant_message_id: Some(next),
                        },
                    )
                    .await
                    {
                        break 'main;
                    }
                    turn_status = None;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::start();
                    last_update_at = tokio::time::Instant::now();
                    prompt_seq += 1;
                    current_prompt_id =
                        prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
                    prompt_stall_deadline =
                        prompt_stall.map(|d| tokio::time::Instant::now() + d);
                    current_prompt_text = text.clone();
                    if let Err(termination) = ensure_current_runtime(governed_runtime.as_deref_mut(), &event_tx, &session_id, &interrupt).await {
                        authorization_termination = Some(termination);
                        turn_status = Some(DoneStatus::Errored);
                        break 'main;
                    }
                    turn = Some(prompt_turn(
                        client.clone(),
                        session_id.clone(),
                        text,
                        current_prompt_id.clone(),
                    ));
                } else if turn.is_none() && !steering_open {
                    // Mailbox closed while the flush waited: nothing left.
                    break 'main;
                }
            },

            // Explicit noRunningTurn from the steering extension proves
            // the adapter has no running turn. After a grace for its racing
            // response, recover the stranded prompt. Silence, tool results,
            // and usage updates must never arm this recovery.
            _ = tokio::time::sleep_until(
                starve_deadline.unwrap_or_else(tokio::time::Instant::now)
            ), if starve_deadline.is_some() && turn.is_some() && !interrupted => {
                starve_deadline = None;
                tracing::warn!(
                    target: "zeron_harness::acp",
                    "prompt response missing past turn-end evidence; settling \
                     the dead turn (and promoting any queued steer)"
                );
                // Drop the dead future: a response that somehow arrives later
                // resolves a closed channel harmlessly.
                turn = None;
                let (prev, _next) = rotate(&mut assistant_message_id);
                if !send(
                    &event_tx,
                    AgentEvent::AssistantMessageCompleted { assistant_message_id: prev },
                )
                .await
                {
                    break 'main;
                }
                let (status, error, receipt_failed) = governed_turn_outcome(
                    governed_runtime.as_deref(),
                    DoneStatus::Completed,
                    None,
                    &mut governed_turn_sequence,
                    &turn_receipt,
                    mcp_audit.as_mut(),
                    Some(&native_actions),
                )
                .await;
                governed_receipt_failed |= receipt_failed;
                turn_status = Some(status);
                if !send(
                    &event_tx,
                    AgentEvent::Done {
                        status,
                        result: None,
                        error,
                        session_id: Some(session_id.clone()),
                        error_class: None,
                    },
                )
                .await
                {
                    break 'main;
                }
                if status != DoneStatus::Completed {
                    break 'main;
                }
                if let Some(text) = queued_steers.pop_front() {
                    let (prev, next) = rotate(&mut assistant_message_id);
                    if !send(
                        &event_tx,
                        AgentEvent::Steered {
                            assistant_message_id: Some(prev),
                            next_assistant_message_id: Some(next),
                        },
                    )
                    .await
                    {
                        break 'main;
                    }
                    turn_status = None;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::start();
                    last_update_at = tokio::time::Instant::now();
                    prompt_seq += 1;
                    current_prompt_id =
                        prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
                    prompt_stall_deadline =
                        prompt_stall.map(|d| tokio::time::Instant::now() + d);
                    current_prompt_text = text.clone();
                    if let Err(termination) = ensure_current_runtime(governed_runtime.as_deref_mut(), &event_tx, &session_id, &interrupt).await {
                        authorization_termination = Some(termination);
                        turn_status = Some(DoneStatus::Errored);
                        break 'main;
                    }
                    turn = Some(prompt_turn(
                        client.clone(),
                        session_id.clone(),
                        text,
                        current_prompt_id.clone(),
                    ));
                } else if !steering_open {
                    // Mirror the normal turn-settled exit: mailbox closed
                    // and nothing left to run — the session is over.
                    break 'main;
                }
            },

            _ = tokio::time::sleep(Duration::from_millis(100)),
                if released.is_none() && !deferred.is_empty() && !interrupted && quiet!() =>
            {
                released = deferred.pop_front();
            },

            steer = async {
                match released.take() {
                    Some(msg) => Some(msg),
                    None => steering.recv().await,
                }
            }, if (released.is_some() || (steering_open && deferred.is_empty())) && !interrupted => match steer {
                Some(msg) => {
                    if msg.config.is_some() && !quiet!() {
                        deferred.push_back(msg);
                        continue 'main;
                    }
                    if let Some(next) = msg.config.as_deref() {
                        let selection = match (&devin_catalog, next.model.as_deref()) {
                            (Some(devin), Some(model)) => {
                                devin.selection(model, &next.model_options).await
                            }
                            _ => None,
                        };
                        match select_session_config(
                            &client,
                            &mut incoming,
                            rules,
                            &session_id,
                            session_options.clone(),
                            next,
                            selection,
                        )
                        .await
                        {
                            Ok(options) => {
                                session_options = options;
                                request.model = next.model.clone();
                                request.reasoning = next.reasoning;
                                request.model_options = next.model_options.clone();
                            }
                            Err(e) => {
                                // The message cannot run as it was sent.
                                let (prev, next) = rotate(&mut assistant_message_id);
                                let message = e.to_string();
                                turn_status = Some(DoneStatus::Errored);
                                if !send(&event_tx, AgentEvent::Steered {
                                    assistant_message_id: Some(prev),
                                    next_assistant_message_id: Some(next),
                                }).await
                                    || !send(&event_tx, AgentEvent::Error { message: message.clone() }).await
                                    || !send(&event_tx, AgentEvent::Done {
                                        status: DoneStatus::Errored,
                                        result: None,
                                        error: Some(message),
                                        session_id: Some(session_id.clone()),
                                        error_class: None,
                                    }).await
                                {
                                    break 'main;
                                }
                                continue 'main;
                            }
                        }
                    }
                    // Same transform as the initial prompt: Claude's
                    // Ultrathink prefix rides every steer too.
                    let text = prepare_session_prompt(
                        harness,
                        governed_runtime.is_some(),
                        prompt_transform,
                        request.reasoning,
                        &msg.prompt,
                    );
                    if turn.is_none() && cancel_flush_deadline.is_some() {
                        // A busy-session cancel is already in flight: this
                        // steer lines up behind it and dispatches at flush.
                        queued_steers.push_back(text);
                    } else if turn.is_none()
                        && (!open_tools.is_empty()
                            || (last_update_at.elapsed() < BUSY_RECENT
                                && prompt_settled_at
                                    .is_none_or(|settled| last_update_at > settled + OWN_TAIL)))
                    {
                        // Mid self-continued turn (see BUSY_RECENT above):
                        // cancel it rather than prompt into the starve.
                        //
                        tracing::info!(
                            target: "zeron_harness::acp",
                            "steer into a self-continuing session; cancelling \
                             the unowned turn before prompting"
                        );
                        client.notify(
                            "session/cancel",
                            Some(json!({ "sessionId": session_id })),
                        );
                        queued_steers.push_back(text);
                        cancel_flush_deadline =
                            Some(tokio::time::Instant::now() + CANCEL_FLUSH);
                    } else if turn.is_none() {
                        // Idle between turns: a steer is simply the next turn.
                        let (prev, next) = rotate(&mut assistant_message_id);
                        if !send(
                            &event_tx,
                            AgentEvent::Steered {
                                assistant_message_id: Some(prev),
                                next_assistant_message_id: Some(next),
                            },
                        )
                        .await
                        {
                            break 'main;
                        }
                        turn_status = None;
                        open_tools.clear();
                        turn_receipt = TurnReceiptEvidence::start();
                        last_update_at = tokio::time::Instant::now();
                        prompt_seq += 1;
                    current_prompt_id =
                        prompt_complete_extension.then(|| format!("zeron-p{prompt_seq}"));
                    prompt_stall_deadline =
                        prompt_stall.map(|d| tokio::time::Instant::now() + d);
                    current_prompt_text = text.clone();
                    if let Err(termination) = ensure_current_runtime(governed_runtime.as_deref_mut(), &event_tx, &session_id, &interrupt).await {
                        authorization_termination = Some(termination);
                        turn_status = Some(DoneStatus::Errored);
                        break 'main;
                    }
                    turn = Some(prompt_turn(
                        client.clone(),
                        session_id.clone(),
                        text,
                        current_prompt_id.clone(),
                    ));
                    } else if steer_ext {
                        // Mid-turn injection via the `_session/steering`
                        // extension: start the call, resolved by its own
                        // select branch. One call in flight at a time;
                        // followers wait in the backlog.
                        if steering_call.is_some() {
                            steer_backlog.push_back(text);
                        } else {
                            let fut = steering_call_future(&client, &session_id, &text);
                            steering_call = Some((text, fut));
                        }
                    } else {
                        // No extension: preempt the generation and continue
                        // the turn with this steer (see `preempt_pending`).
                        queued_steers.push_back(text);
                        preempt_pending = preempt_steers;
                        if preempt_pending
                            && !preempt_sent
                            && open_tools.is_empty()
                        {
                            client.notify(
                                "session/cancel",
                                Some(json!({ "sessionId": session_id })),
                            );
                            preempt_sent = true;
                        }
                    }
                }
                None => {
                    steering_open = false;
                    if turn.is_none() && queued_steers.is_empty() {
                        break 'main;
                    }
                }
            },

            // End the prompt in flight, not the agent: `session/cancel`
            // settles it `cancelled` and the session takes the next prompt
            // (background work the agent holds keeps running). Steers still
            // waiting for this turn's end go with it.
            _ = turn_control.stop_requested(), if !interrupted => {
                queued_steers.clear();
                steer_backlog.clear();
                // A steer still in flight goes with the turn too: its answer
                // (promptRequired, once the turn is cancelled) would queue it
                // again and run the cancelled message after all.
                steering_call = None;
                deferred.clear();
                released = None;
                preempt_pending = false;
                if turn.is_some() {
                    stopping = true;
                    if !preempt_sent {
                        client.notify("session/cancel", Some(json!({ "sessionId": session_id })));
                    }
                } else {
                    // Between turns: nothing to cancel. Settle the stop so the
                    // host sees the turn over.
                    turn_status = Some(DoneStatus::Interrupted);
                    if !send(&event_tx, AgentEvent::Done {
                        status: DoneStatus::Interrupted,
                        result: None,
                        error: None,
                        session_id: Some(session_id.clone()),
                        error_class: None,
                    }).await {
                        break 'main;
                    }
                }
            },

            _ = interrupt.cancelled(), if !interrupt_sent => {
                interrupt_sent = true;
                interrupted = true;
                if turn.is_some() {
                    client.notify("session/cancel", Some(json!({ "sessionId": session_id })));
                    // Escalate if the agent doesn't wind down (stopReason
                    // "cancelled") within the grace periods.
                    if let Some(pid) = crate::process::signal_target(&child) {
                        escalation_target = Some(pid);
                        escalation_deadline = Some(tokio::time::Instant::now() + interrupt_grace);
                    }
                } else {
                    // Idle between turns: nothing to cancel — the terminal
                    // bookkeeping below still guarantees Done { Interrupted }.
                    break 'main;
                }
            },

            // Prompt-stall watchdog: a prompt was sent and NOTHING has come
            // back on the wire at all — no queue bookkeeping, no updates, no
            // requests. Healthy grok acknowledges within milliseconds; total
            // silence past the bound is a wedged agent (stale shared leader,
            // launch-time update check). Surface a visible error instead of
            // indefinite Working.
            _ = tokio::time::sleep_until(
                prompt_stall_deadline.unwrap_or_else(tokio::time::Instant::now),
            ), if prompt_stall_deadline.is_some() && turn.is_some() && !interrupted => {
                let _ = send(
                    &event_tx,
                    AgentEvent::Error {
                        message: format!(
                            "{agent_name} did not respond to the prompt at all \
                             (no wire activity for {}s). {}",
                            prompt_stall.map(|d| d.as_secs()).unwrap_or(0),
                            stall_hint,
                        ),
                    },
                )
                .await;
                turn_status = Some(DoneStatus::Errored);
                let _ = send(
                    &event_tx,
                    AgentEvent::Done {
                        status: DoneStatus::Errored,
                        result: None,
                        error: Some(format!(
                            "{agent_name} is unresponsive — the run was closed."
                        )),
                        session_id: Some(session_id.clone()),
                        error_class: None,
                    },
                )
                .await;
                break 'main;
            },

            // Keep escalation in the owner task: it cannot outlive child.wait()
            // or signal a pid after the child has been reaped.
            _ = tokio::time::sleep_until(escalation_deadline.unwrap_or_else(tokio::time::Instant::now)),
                if escalation_deadline.is_some() => {
                // Once signal escalation starts, a late prompt response no longer
                // owns this turn (including any usage attached to that response).
                turn = None;
                if let Some(target) = &escalation_target {
                    send_signal(target, escalation_signal);
                }
                escalation_deadline = match escalation_signal {
                    Signal::Term => {
                        escalation_signal = Signal::Kill;
                        Some(tokio::time::Instant::now() + kill_grace)
                    }
                    Signal::Kill => None,
                };
            },

            _ = event_tx.closed() => break 'main,
        }
    }

    // A vanished Devin process cannot send subagent_completed. Settle every
    // open nested transcript before the parent's terminal Done.
    let subagent_status = if interrupted {
        DoneStatus::Interrupted
    } else {
        DoneStatus::Errored
    };
    for event in subagents.finish_open(subagent_status) {
        if !send(&event_tx, event).await {
            break;
        }
    }

    // Terminal bookkeeping: never end the stream without a Done unless the
    // consumer already hung up.
    if !event_tx.is_closed() {
        if interrupted && !done_after_interrupt {
            let _ = event_tx
                .send(Ok(AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: Some(session_id.clone()),
                    error_class: None,
                }))
                .await;
        } else if !interrupted && turn_status.is_none() {
            // A child killed mid-turn must not read as a silent success.
            let status = match child_exit {
                Some(status) => status,
                None => tokio::time::timeout(Duration::from_millis(200), child.wait())
                    .await
                    .ok()
                    .and_then(Result::ok),
            };
            child.request_group_shutdown();
            stderr_tail.wait_closed().await;
            let _ = event_tx
                .send(Ok(AgentEvent::Done {
                    status: DoneStatus::Errored,
                    result: None,
                    error: Some(crate::crash_message(agent_name, status, &stderr_tail)),
                    session_id: Some(session_id.clone()),
                    error_class: None,
                }))
                .await;
        }
    }

    child.shutdown(kill_grace).await;
    if let Some(termination) = authorization_termination {
        termination
    } else if governed_receipt_failed {
        "error"
    } else if interrupted {
        "cancelled"
    } else if turn_status == Some(DoneStatus::Interrupted) {
        "cancelled"
    } else if turn_status == Some(DoneStatus::Completed) {
        "success"
    } else {
        "error"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_browser_suppression_falls_back_to_zerons_noop_mode() {
        let present = std::env::current_exe().unwrap();
        assert_eq!(
            unix_noop_browser(&[Path::new("/missing/true"), &present], None).unwrap(),
            format!("{} %s", present.display())
        );
        let missing = [
            Path::new("/missing/usr/bin/true"),
            Path::new("/missing/bin/true"),
        ];
        assert_eq!(
            unix_noop_browser(&missing, Some(Path::new("/opt/My Apps/zeron"))).unwrap(),
            "'/opt/My Apps/zeron' --noop-browser %s"
        );
        for path in ["/opt/a:b/zeron", "/opt/it's/zeron", "/opt/100%s/zeron"] {
            assert!(
                unix_noop_browser(&missing, Some(Path::new(path))).is_err(),
                "{path}"
            );
        }
        assert!(unix_noop_browser(&missing, None).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signed_release_must_report_the_registry_version() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("agy_acp_server.par");
        std::fs::write(
            &server,
            "#!/bin/sh\necho 'Built from changelist 1 based on //depot/branches/agy_acp_server_release_branch/973763860.1'\necho 'Build label: 1.2.0'\n",
        )
        .unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        confirm_reported_version(&server, "1.2.0").await.unwrap();
        let error = confirm_reported_version(&server, "9.9.9")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("contains 1.2.0"), "{error}");

        std::fs::write(&server, "#!/bin/sh\necho 'agy 9.9.9'\n").unwrap();
        let error = confirm_reported_version(&server, "9.9.9")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no build label"), "{error}");
    }

    #[test]
    fn antigravity_build_version_reads_the_label_not_the_branch() {
        let legacy = "Built from changelist 975248206 based on //depot/branches/agy_acp_server_release_branch/973763860.1/google3\nBuild label: agy_acp_server_1.1.1";
        assert_eq!(antigravity_build_version(legacy).as_deref(), Some("1.1.1"));
        assert_eq!(
            antigravity_build_version("Build label: 1.2.1\nBuild platform: darwin_arm64")
                .as_deref(),
            Some("1.2.1")
        );
        assert_eq!(antigravity_build_version("Build label: nightly"), None);
        assert_eq!(antigravity_build_version("Built on Sep 2"), None);
    }

    #[test]
    fn windows_browser_suppression_quotes_the_executable_path() {
        let command = windows_noop_browser(Path::new(r"C:\Program Files\Zeron\zeron.exe"))
            .expect("browser command");
        assert_eq!(
            command,
            r#""C:\\Program Files\\Zeron\\zeron.exe" --noop-browser %s"#
        );
        for path in [r"C:\semi;colon\zeron.exe", r"C:\percent%s\zeron.exe"] {
            assert!(windows_noop_browser(Path::new(path)).is_err());
        }
    }

    #[test]
    fn antigravity_discovery_budget_covers_cold_start_without_changing_handshake() {
        let harness = AcpHarness::antigravity();
        assert_eq!(harness.model_discovery_timeout, Duration::from_secs(90));
        assert_eq!(harness.handshake_timeout, Duration::from_secs(120));
        assert_eq!(
            AcpHarness::grok().model_discovery_timeout,
            Duration::from_secs(10)
        );
    }

    fn all_antigravity_auth_methods() -> Value {
        json!({
            "authMethods": [
                {"id": "oauth-personal"},
                {"id": "oauth-business"},
                {"id": "agent-platform"},
                {"id": "gemini-api-key"}
            ]
        })
    }

    fn settings_holding(body: &str) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("antigravity-acp");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, body).unwrap();
        (home, path)
    }

    #[test]
    fn antigravity_sign_in_preserves_an_advertised_configured_method() {
        let initialized = all_antigravity_auth_methods();
        assert_eq!(
            sign_in_auth_method(
                &initialized,
                "oauth-personal",
                Some(&ConfiguredAuthMethod::new("oauth-business".into()))
            )
            .unwrap(),
            "oauth-business"
        );
        assert_eq!(
            sign_in_auth_method(&initialized, "oauth-personal", None).unwrap(),
            "oauth-personal"
        );
    }

    #[test]
    fn antigravity_sign_in_refuses_to_replace_an_unavailable_configured_method() {
        let initialized = json!({
            "authMethods": [{"id": "oauth-personal"}]
        });
        let error = sign_in_auth_method(
            &initialized,
            "oauth-personal",
            Some(&ConfiguredAuthMethod::new("oauth-business".into())),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("configured auth method oauth-business")
        );
    }

    #[test]
    fn antigravity_sign_in_resolves_the_vertex_ai_alias() {
        assert_eq!(
            sign_in_auth_method(
                &all_antigravity_auth_methods(),
                "oauth-personal",
                Some(&ConfiguredAuthMethod::new("vertex-ai".into()))
            )
            .unwrap(),
            "agent-platform"
        );
    }

    #[test]
    fn antigravity_sign_in_still_refuses_an_unknown_configured_method() {
        let error = sign_in_auth_method(
            &all_antigravity_auth_methods(),
            "oauth-personal",
            Some(&ConfiguredAuthMethod::new("totally-made-up".into())),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("configured auth method totally-made-up")
        );
    }

    #[test]
    fn antigravity_settings_reader_accepts_plain_json() {
        let (_home, path) = settings_holding(r#"{"auth": {"type": "oauth-business"}}"#);
        assert_eq!(
            configured_auth_method_in(&path)
                .unwrap()
                .unwrap()
                .configured,
            "oauth-business"
        );
    }

    #[test]
    fn antigravity_settings_reader_accepts_hjson() {
        let (_home, path) = settings_holding(
            "{\n  // the account this machine signs in with\n  auth: {\n    type: gemini-api-key\n  }\n}\n",
        );
        let method = configured_auth_method_in(&path).unwrap().unwrap();
        assert_eq!(method.configured, "gemini-api-key");
        assert_eq!(method.canonical, "gemini-api-key");
    }

    #[test]
    fn antigravity_settings_reader_canonicalizes_vertex_ai() {
        let (_home, path) = settings_holding(r#"{"auth": {"type": "vertex-ai"}}"#);
        let method = configured_auth_method_in(&path).unwrap().unwrap();
        assert_eq!(method.configured, "vertex-ai");
        assert_eq!(method.canonical, "agent-platform");
    }

    #[test]
    fn antigravity_settings_reader_reports_no_method_when_unset() {
        let (_home, empty) = settings_holding("{}");
        assert!(configured_auth_method_in(&empty).unwrap().is_none());

        let (_home, blank) = settings_holding(r#"{"auth": {"type": ""}}"#);
        assert!(configured_auth_method_in(&blank).unwrap().is_none());

        let (missing, _) = settings_holding("{}");
        let absent = missing.path().join("nowhere").join("settings.json");
        assert!(configured_auth_method_in(&absent).unwrap().is_none());
    }

    #[test]
    fn antigravity_home_expands_a_home_relative_gemini_home() {
        let home = tempfile::tempdir().unwrap();
        let expanded =
            antigravity_paths::expand_user(Path::new("~/gemini-home"), Some(home.path())).unwrap();
        assert_eq!(expanded, home.path().join("gemini-home"));

        assert_eq!(
            antigravity_paths::expand_user(Path::new("~"), Some(home.path())).unwrap(),
            home.path()
        );
        assert_eq!(
            antigravity_paths::expand_user(Path::new("/absolute/gemini"), Some(home.path()))
                .unwrap(),
            Path::new("/absolute/gemini")
        );
        assert!(antigravity_paths::expand_user(Path::new("~/gemini"), None).is_err());
    }

    #[test]
    fn antigravity_home_relative_settings_still_resolve_the_configured_method() {
        let home = tempfile::tempdir().unwrap();
        let gemini_home =
            antigravity_paths::expand_user(Path::new("~/.gemini"), Some(home.path())).unwrap();
        let dir = gemini_home.join("antigravity-acp");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"auth": {"type": "oauth-business"}}"#,
        )
        .unwrap();

        let method = configured_auth_method_in(&dir.join("settings.json"))
            .unwrap()
            .unwrap();
        assert_eq!(method.canonical, "oauth-business");
    }

    fn selected_auth_in_home(gemini_home: &Path) -> String {
        let configured =
            configured_auth_method_in(&gemini_home.join("antigravity-acp").join("settings.json"))
                .unwrap();
        sign_in_auth_method(
            &all_antigravity_auth_methods(),
            "oauth-personal",
            configured.as_ref(),
        )
        .unwrap()
    }

    fn write_business_auth(gemini_home: &Path) {
        let settings = gemini_home.join("antigravity-acp");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("settings.json"),
            r#"{"auth":{"type":"oauth-business"}}"#,
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_named_home_settings_preserve_business_auth() {
        let (username, real_home) = antigravity_paths::passwd_entry(None).unwrap();
        let directory = tempfile::tempdir_in(&real_home).unwrap();
        write_business_auth(directory.path());
        let path =
            PathBuf::from(format!("~{username}")).join(directory.path().file_name().unwrap());
        let unrelated_home = tempfile::tempdir().unwrap();
        let resolved = antigravity_paths::resolve_home(
            Some(&path),
            Some(unrelated_home.path()),
            unrelated_home.path(),
        )
        .unwrap();
        assert_eq!(resolved, directory.path());
        assert_eq!(selected_auth_in_home(&resolved), "oauth-business");
    }

    #[test]
    fn antigravity_relative_home_settings_use_the_child_working_directory() {
        let parent_cwd = tempfile::tempdir().unwrap();
        let child_cwd = tempfile::tempdir().unwrap();
        let relative = Path::new("relative-gemini-home");
        write_business_auth(&child_cwd.path().join(relative));
        assert!(!parent_cwd.path().join(relative).exists());
        let resolved = antigravity_paths::resolve_home(
            Some(relative),
            Some(child_cwd.path()),
            child_cwd.path(),
        )
        .unwrap();
        assert_eq!(resolved, child_cwd.path().join(relative));
        assert_eq!(selected_auth_in_home(&resolved), "oauth-business");
        let command_home = parent_cwd.path().join(&resolved);
        assert_eq!(selected_auth_in_home(&command_home), "oauth-business");
    }

    #[test]
    fn antigravity_empty_home_fails_before_auth_selection() {
        let child_cwd = tempfile::tempdir().unwrap();
        assert!(
            antigravity_paths::resolve_home(
                Some(Path::new("")),
                Some(child_cwd.path()),
                child_cwd.path(),
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_unknown_named_home_fails_before_auth_selection() {
        let cwd = tempfile::tempdir().unwrap();
        let path = PathBuf::from(format!("~zeron-missing-{}", uuid::Uuid::new_v4()));
        assert!(
            antigravity_paths::resolve_home(Some(&path), Some(cwd.path()), cwd.path()).is_err()
        );
    }

    #[test]
    fn antigravity_sign_in_accepts_the_configured_method_url() {
        assert_eq!(
            sign_in_url("Continue at https://business.example.test/login?id=7."),
            Some("https://business.example.test/login?id=7".into())
        );
        assert_eq!(
            sign_in_url("Open http://127.0.0.1:8080/callback"),
            Some("http://127.0.0.1:8080/callback".into())
        );
    }

    /// runs in a child process, since installs resolve through the
    /// process-wide `ZERON_ADAPTERS_DIR`.
    #[cfg(any(unix, windows))]
    #[test]
    fn antigravity_launches_the_newest_trusted_install_and_prunes_the_rest() {
        let Ok(adapters) = std::env::var("ZERON_TEST_AGY_ADAPTERS") else {
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "acp::tests::antigravity_launches_the_newest_trusted_install_and_prunes_the_rest",
                    "--nocapture",
                ])
                .env("ZERON_ADAPTERS_DIR", root.path())
                .env("ZERON_TEST_AGY_ADAPTERS", root.path())
                .env("PATH", root.path().join("bin"))
                .env("ZERON_NO_LOGIN_SHELL", "1")
                .env_remove("ANTIGRAVITY_ACP_EXECUTABLE")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let (Some(current), Some(legacy)) = (antigravity_archive(), antigravity_legacy_archive())
        else {
            return;
        };
        let root = PathBuf::from(adapters).join(ANTIGRAVITY_ARCHIVE_NAME);
        let install = |version: &str, marker: &str| {
            let dir = root.join(version);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(crate::adapter_install::OK_MARKER), marker).unwrap();
            let server = dir.join(antigravity_entry());
            std::fs::write(&server, "").unwrap();
            server
        };
        let harness = AcpHarness::antigravity();
        assert!(!harness.installed());

        let legacy_server = install(legacy.version, legacy.sha512);
        assert!(harness.installed());
        assert_eq!(harness.executable_path(), Some(legacy_server.clone()));
        assert!(is_managed_antigravity_server(&legacy_server));

        let current_server = install(current.version, current.sha512);
        install("9.0.0", "tampered");
        install("not-a-version", ANTIGRAVITY_SIGNED_MARKER);
        assert_eq!(harness.executable_path(), Some(current_server.clone()));
        assert!(!is_managed_antigravity_server(&legacy_server));

        let signed_server = install("99.0.0", ANTIGRAVITY_SIGNED_MARKER);
        let newest = if crate::code_signature::SUPPORTED {
            signed_server
        } else {
            current_server.clone()
        };
        assert_eq!(harness.executable_path(), Some(newest.clone()));
        assert!(is_managed_antigravity_server(&newest));

        #[cfg(unix)]
        let mut running = {
            let mut command = std::process::Command::new("/bin/sh");
            command
                .args(["-c", "while :; do /bin/sleep 0.1; done"])
                .arg(&legacy_server);
            command
        };
        #[cfg(windows)]
        let mut running = {
            let system = std::env::var_os("SystemRoot").unwrap();
            std::fs::copy(
                Path::new(&system).join("System32").join("PING.EXE"),
                &legacy_server,
            )
            .unwrap();
            let mut command = std::process::Command::new(&legacy_server);
            command.args(["-n", "60", "127.0.0.1"]);
            command
        };
        let mut running = running
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        prune_superseded_antigravity_installs();
        assert!(legacy_server.is_file(), "a running server is kept");
        assert_eq!(current_server.is_file(), newest == current_server);
        assert!(newest.is_file());
        assert!(
            root.join("9.0.0").is_dir(),
            "untrusted installs are left alone"
        );
        assert!(root.join("not-a-version").is_dir());

        running.kill().unwrap();
        running.wait().unwrap();
        // windows can hold an exited image's mapping for a moment
        for _ in 0..50 {
            prune_superseded_antigravity_installs();
            if !legacy_server.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(!legacy_server.exists());
        assert_eq!(harness.executable_path(), Some(newest));
        let leftovers: Vec<_> = std::fs::read_dir(root.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".trash-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// downloads google's real archive (~110 MB). run with
    /// `ZERON_TEST_AGY_LIVE_SIGNED=1 ZERON_ADAPTERS_DIR=<empty dir>`.
    #[tokio::test]
    async fn antigravity_live_release_is_refused_when_it_misreports_its_version() {
        if std::env::var_os("ZERON_TEST_AGY_LIVE_SIGNED").is_none() {
            return;
        }
        let pin = antigravity_archive().unwrap();
        // google's signed archive, listed under a version it does not contain
        let release = AntigravityRelease {
            version: "9.9.9".into(),
            archive_url: Some(pin.url.to_owned()),
        };
        assert!(release.installable());
        let error = install_antigravity_release(&release).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("contains {}", pin.version)),
            "{error}"
        );
        assert!(trusted_antigravity_installs().is_empty());
        let adapters = crate::adapter_install::adapters_root().unwrap();
        assert!(
            !adapters
                .join(ANTIGRAVITY_ARCHIVE_NAME)
                .join("9.9.9")
                .exists()
        );
    }

    #[test]
    fn antigravity_registry_release_accepts_only_google_hosted_archives() {
        let Some(platform) = antigravity_registry_platform() else {
            return;
        };
        let manifest = |version: &str, archive: &str, cmd: &str| {
            json!({
                "id": "antigravity-acp",
                "version": version,
                "distribution": {"binary": {platform: {"archive": archive, "cmd": cmd}}}
            })
        };
        let url = "https://dl.google.com/agy-extensions/releases/x/agy-acp-server-1.3.0.zip";
        let cmd = format!("./{}", antigravity_entry());
        let release = antigravity_release(&manifest("1.3.0", url, &cmd)).unwrap();
        assert_eq!(release.version, "1.3.0");
        assert_eq!(release.archive_url.as_deref(), Some(url));
        assert_eq!(release.installable(), crate::code_signature::SUPPORTED);

        for rejected in [
            "http://dl.google.com/agy-extensions/releases/x.zip",
            "https://dl.google.com.evil.test/agy-extensions/releases/x.zip",
            "https://dl.google.com:8443/agy-extensions/releases/x.zip",
            "https://user@dl.google.com/agy-extensions/releases/x.zip",
            "https://dl.google.com/other/x.zip",
            "https://example.com/agy-extensions/releases/x.zip",
        ] {
            let release = antigravity_release(&manifest("1.3.0", rejected, &cmd)).unwrap();
            assert_eq!(release.archive_url, None, "{rejected}");
            assert!(!release.installable(), "{rejected}");
        }
        let renamed = antigravity_release(&manifest("1.3.0", url, "./other_server")).unwrap();
        assert_eq!(renamed.archive_url, None);

        assert!(antigravity_release(&manifest("latest", url, &cmd)).is_none());
        assert!(antigravity_release(&manifest("../1.3.0", url, &cmd)).is_none());
        assert!(antigravity_release(&json!({"id": "other", "version": "1.3.0"})).is_none());

        if let Some(pin) = antigravity_archive() {
            let pinned =
                antigravity_release(&json!({"id": "antigravity-acp", "version": pin.version}))
                    .unwrap();
            assert!(
                pinned.installable(),
                "the pinned digest needs no registry archive"
            );
        }
    }

    #[test]
    fn devin_initialize_enables_only_the_supported_subagent_stream() {
        let devin = initialize_params(HarnessId::Devin);
        let meta = &devin["clientCapabilities"]["_meta"];
        assert_eq!(meta["cognition.ai/subagentSupport"], true);
        assert!(meta.get("cognition.ai/subagentControl").is_none());

        let grok = initialize_params(HarnessId::Grok);
        assert!(grok["clientCapabilities"].get("_meta").is_none());
    }

    fn test_host_model_binding(provider: &str, model: &str) -> HostModelBinding {
        HostModelBinding::zeron_selected(provider, model, "zeron-desktop:test")
            .expect("valid test host model binding")
    }

    #[test]
    fn governed_omp_prompt_explains_the_public_company_os_tool_name() {
        let prompt = prepare_session_prompt(
            HarnessId::Omp,
            true,
            identity_transform,
            None,
            "Call company_os_health exactly once.",
        );

        assert!(prompt.starts_with("Company OS tool-name bridge for Oh My Pi:"));
        assert!(prompt.contains("`company_os_health` -> `mcp__company_os_health`"));
        assert!(prompt.contains("Call company_os_health exactly once."));
        assert!(prompt.contains("result = await company_os.health({})\nprint(result)"));
    }

    #[test]
    fn governed_subscription_prompt_forbids_native_subagents() {
        for harness in [HarnessId::ClaudeCode, HarnessId::Codex] {
            let prompt = prepare_session_prompt(
                harness,
                true,
                identity_transform,
                None,
                "Delegate the bounded research task.",
            );
            assert!(prompt.contains("Never use the provider's native subagent or Task action"));
            assert!(prompt.contains("`company_os_delegate_subagent`"));
            assert!(prompt.contains("governed Company OS child task/run"));
        }
    }

    #[test]
    fn direct_subscription_prompt_has_no_governed_delegation_contract() {
        for harness in [HarnessId::ClaudeCode, HarnessId::Codex] {
            let prompt = prepare_session_prompt(
                harness,
                false,
                identity_transform,
                None,
                "Explain this repository.",
            );
            assert_eq!(prompt, "Explain this repository.");
        }
    }

    #[test]
    fn direct_omp_prompt_does_not_claim_a_governed_company_os_bridge() {
        let prompt = prepare_session_prompt(
            HarnessId::Omp,
            false,
            identity_transform,
            None,
            "Explain this repository.",
        );

        assert_eq!(prompt, "Explain this repository.");
    }

    #[test]
    fn company_os_missing_authority_is_an_authorization_panel_not_a_crash() {
        let missing = HarnessError::Protocol(
            "session/new: authorization required: verified principal lacks required scope company_os:tasks"
                .to_owned(),
        );
        assert!(company_os_authorization_required(
            HarnessId::CompanyOs,
            &missing
        ));
        assert!(!company_os_authorization_required(
            HarnessId::ClaudeCode,
            &missing
        ));
        assert!(!company_os_authorization_required(
            HarnessId::CompanyOs,
            &HarnessError::Protocol("initialize: malformed response".to_owned())
        ));
    }

    #[test]
    fn company_os_review_url_uses_the_configured_console_base() {
        assert_eq!(
            company_os_review_url_for_base("http://127.0.0.1:3050/"),
            "http://127.0.0.1:3050/workspace/governance"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unavailable_readiness_refuses_before_company_os_admission_or_provider_launch() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temporary broker directory");
        let broker = temp
            .path()
            .join(crate::runtime_policy::PROVIDER_BROKER_NAME);
        let provider_launch_marker = temp.path().join("provider-launched");
        std::fs::write(
            &broker,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then\n\
                   echo 'company-os-provider-broker 0.0.0-test'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"--readiness-batch\" ]; then\n\
                   exit 1\n\
                 fi\n\
                 if [ \"$1\" = \"--readiness\" ]; then\n\
                   printf '%s\\n' '{{\"schema\":\"hsm.company_os.provider_readiness.v1\",\"harness\":\"omp\",\"model\":\"openai-codex/gpt-5.4-mini\",\"status\":\"quota_exhausted\",\"message\":\"Codex subscription usage is exhausted\",\"retryAt\":\"2026-08-23T03:48:54+00:00\"}}'\n\
                   exit 0\n\
                 fi\n\
                 printf 'launched: %s' \"$*\" > '{}'\n\
                 exit 97\n",
                provider_launch_marker.display()
            ),
        )
        .expect("write fake broker");
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755))
            .expect("make fake broker executable");

        let harness = AcpHarness::governed(HarnessId::Omp)
            .expect("OMP has a governed lane")
            .with_executable(&broker);
        let error = match harness
            .spawn_run_agent(Some("/tmp"), Some("openai-codex/gpt-5.4-mini"), None, false)
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("quota exhaustion must refuse before admission"),
        };
        let message = error.to_string();
        assert!(
            message
                .contains("Codex subscription usage is exhausted until 2026-08-23T03:48:54+00:00")
        );
        assert!(
            message.contains(
                "no governed provider turn, Company OS admission, or MCP call was started"
            )
        );
        assert!(
            !provider_launch_marker.exists(),
            "the broker was invoked beyond readiness probes: {:?}",
            std::fs::read_to_string(&provider_launch_marker).ok()
        );
    }

    #[test]
    fn governed_broker_environment_contains_identity_but_no_provider_secret() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "company".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "claude-code".into(),
            host_model_binding: test_host_model_binding("claude-code", "anthropic/claude-sonnet"),
            run_id: "00000000-0000-0000-0000-000000000001".into(),
            policy_version: Some("v1".into()),
            signed_payload: "signed-payload".into(),
            signature: "signed-signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let names: Vec<_> = broker_environment(&grant, &[7; 32], false)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.contains(&"COMPANY_OS_BROKER_PROVIDER".to_owned()));
        assert!(names.contains(&"COMPANY_OS_BROKER_RUN_ID".to_owned()));
        assert!(names.contains(&"COMPANY_OS_BROKER_MODEL".to_owned()));
        assert!(names.contains(&"HSM_RUN_CAPABILITY_VERIFYING_KEY".to_owned()));
        assert!(!names.contains(&"COMPANY_OS_BROKER_DESKTOP_AGENT_PRINCIPAL".to_owned()));
        let device_environment = broker_environment(&grant, &[7; 32], true);
        assert_eq!(
            device_environment
                .iter()
                .find(|(name, _)| name == "COMPANY_OS_BROKER_DESKTOP_AGENT_PRINCIPAL")
                .map(|(_, value)| value.as_str()),
            Some(grant.principal.as_str()),
            "only a device-issued binding selects the separate task sidecar cache"
        );
        assert!(names.iter().all(|name| {
            if name == "HSM_RUN_CAPABILITY_VERIFYING_KEY" {
                return true;
            }
            !["TOKEN", "SECRET", "KEY", "PASSWORD", "BEARER"]
                .iter()
                .any(|marker| name.contains(marker))
        }));
    }

    #[test]
    fn every_standard_acp_governed_lane_gets_one_secret_free_company_os_mcp_descriptor() {
        for provider in ["claude-code", "codex", "omp"] {
            let runtime = GovernedRuntime {
                device_issued_task_binding: false,
                grant_file: None,
                renewal: None,
                renewal_retry_at: None,
                binding: CompanyOsBinding {
                    api_base: "http://127.0.0.1:3847".into(),
                    company_id: "00000000-0000-4000-8000-000000000001".into(),
                    principal_token: "host-secret-never-serialized".into(),
                    api_bearer_token: "bearer-secret-never-serialized".into(),
                    run_capability_verifying_key: vec![0; 32],
                },
                grant: CompanyOsRuntimeGrant {
                    company_id: "00000000-0000-4000-8000-000000000001".into(),
                    principal: "owner".into(),
                    scopes: "company_os:tasks".into(),
                    provider: provider.into(),
                    host_model_binding: test_host_model_binding(provider, "provider/model"),
                    run_id: "00000000-0000-4000-8000-000000000002".into(),
                    policy_version: Some("allow-v1".into()),
                    signed_payload: "signed-payload".into(),
                    signature: "signed-signature".into(),
                    mcp_tools: vec!["company_os_health".into()],
                    workspace_roots: vec!["/workspace".into()],
                    command_prefixes: vec!["git status".into()],
                    egress_domains: vec!["localhost".into()],
                    allow_subagents: false,
                    risk_ceiling: 0.65,
                    expires_at_unix: i64::MAX,
                },
                broker_executable: PathBuf::from("/opt/company-os-provider-broker"),
            };

            let descriptors = governed_mcp_servers(Some(&runtime)).expect("valid descriptor");
            assert_eq!(descriptors.len(), 1, "{provider}");
            let descriptor = &descriptors[0];
            assert_eq!(descriptor["name"], "company-os");
            assert_eq!(descriptor["command"], "/opt/company-os-provider-broker");
            assert_eq!(descriptor["args"], json!(["--mcp"]));
            assert!(
                descriptor["env"]
                    .as_array()
                    .is_some_and(|env| !env.is_empty())
            );
            let serialized = descriptor.to_string();
            assert!(!serialized.contains("host-secret-never-serialized"));
            assert!(!serialized.contains("bearer-secret-never-serialized"));
            assert!(!serialized.contains("TOKEN"));
            assert!(!serialized.contains("BEARER"));
            assert!(!serialized.contains("API_KEY"));
        }
    }

    #[test]
    fn direct_lanes_get_no_company_os_mcp_and_openrouter_does_not_get_a_duplicate() {
        assert!(governed_mcp_servers(None).unwrap().is_empty());
        let runtime = GovernedRuntime {
            device_issued_task_binding: false,
            grant_file: None,
            renewal: None,
            renewal_retry_at: None,
            binding: CompanyOsBinding {
                api_base: "http://127.0.0.1:3847".into(),
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal_token: "principal-secret".into(),
                api_bearer_token: "api-secret".into(),
                run_capability_verifying_key: vec![0; 32],
            },
            grant: CompanyOsRuntimeGrant {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                provider: "openrouter".into(),
                host_model_binding: test_host_model_binding("openrouter", "stealth/ox-alpha"),
                run_id: "00000000-0000-4000-8000-000000000002".into(),
                policy_version: Some("allow-v1".into()),
                signed_payload: "signed-payload".into(),
                signature: "signed-signature".into(),
                mcp_tools: vec!["company_os_health".into()],
                workspace_roots: vec!["/workspace".into()],
                command_prefixes: vec!["git status".into()],
                egress_domains: vec!["localhost".into()],
                allow_subagents: false,
                risk_ceiling: 0.65,
                expires_at_unix: i64::MAX,
            },
            broker_executable: PathBuf::from("/opt/company-os-provider-broker"),
        };
        assert!(governed_mcp_servers(Some(&runtime)).unwrap().is_empty());
        let mut pi_runtime = runtime;
        pi_runtime.grant.provider = "pi".into();
        assert!(governed_mcp_servers(Some(&pi_runtime)).unwrap().is_empty());
    }

    #[test]
    fn company_os_environment_delivers_identity_and_governed_model() {
        let launch = CompanyOsLaunch {
            authorization: VerifiedCompanyAuthorization {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                role: "owner".into(),
            },
            governed_model: Some("qwen/qwen3-coder".into()),
        };
        let environment = company_os_environment(&launch);
        assert!(environment.contains(&(
            "HSM_ACP_VERIFIED_COMPANY_ID".to_owned(),
            "00000000-0000-4000-8000-000000000001".to_owned()
        )));
        assert!(environment.contains(&(
            "HSM_ACP_VERIFIED_MODEL".to_owned(),
            "qwen/qwen3-coder".to_owned()
        )));
        let binding = environment
            .iter()
            .find(|(name, _)| name == "HSM_ACP_VERIFIED_HOST_MODEL_BINDING")
            .map(|(_, value)| serde_json::from_str::<Value>(value).expect("binding JSON"))
            .expect("direct Company OS launch must carry model authority");
        assert_eq!(binding["source"], "company_adopted_fallback");
        assert_eq!(binding["attestation"]["authority"], "company_os");
        assert_eq!(binding["effective_model"], "qwen/qwen3-coder");
        assert!(environment.iter().all(|(name, _)| {
            !["TOKEN", "SECRET", "KEY", "PASSWORD", "BEARER"]
                .iter()
                .any(|marker| name.contains(marker))
        }));
    }

    #[test]
    fn company_os_environment_without_adopted_model_leaves_launcher_fallback_alone() {
        let launch = CompanyOsLaunch {
            authorization: VerifiedCompanyAuthorization {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                role: "owner".into(),
            },
            governed_model: None,
        };
        assert!(
            company_os_environment(&launch)
                .iter()
                .all(|(name, _)| name != "HSM_ACP_VERIFIED_MODEL"),
            "no adopted model must mean no host-attested override, so the launcher's explicit fallback policy still applies"
        );
    }

    #[test]
    fn company_os_execution_refuses_missing_or_unresolved_model_authority() {
        assert!(require_company_os_run_model(None).is_err());
        let unresolved = CompanyOsLaunch {
            authorization: VerifiedCompanyAuthorization {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                role: "owner".into(),
            },
            governed_model: None,
        };
        assert!(require_company_os_run_model(Some(&unresolved)).is_err());
        let resolved = CompanyOsLaunch {
            governed_model: Some("company/adopted-model".into()),
            ..unresolved
        };
        assert!(require_company_os_run_model(Some(&resolved)).is_ok());
    }

    #[tokio::test]
    async fn company_os_policy_picker_uses_the_governed_omp_free_router() {
        let harness = AcpHarness::company_os().with_executable("/tmp/company-os-provider-broker");
        let (program, args) = harness
            .launch_command()
            .expect("Company OS policy must resolve through the broker");
        assert_eq!(program, PathBuf::from("/tmp/company-os-provider-broker"));
        assert_eq!(
            args,
            vec![
                "--provider".to_owned(),
                "omp".to_owned(),
                "--protocol".to_owned(),
                "acp".to_owned(),
            ]
        );
        let models = harness
            .models()
            .await
            .expect("governed catalog never errors");
        assert_eq!(models[0].id, "openrouter/openrouter/free");
        assert_eq!(models[0].label, "Company OS policy");
        assert_eq!(models[1].id, "openrouter/openai/gpt-4.1-mini");
        assert!(models[1].label.contains("paid"));
        assert!(
            prepare_session_prompt(
                HarnessId::CompanyOs,
                true,
                company_os_spec().prompt_transform,
                None,
                "Call company_os_health",
            )
            .starts_with("Company OS tool-name bridge for Oh My Pi:")
        );
    }

    #[test]
    fn openrouter_company_os_card_uses_the_governed_omp_compatibility_route() {
        let harness = AcpHarness::governed(HarnessId::OpenRouter)
            .expect("OpenRouter has a governed lane")
            .with_executable("/tmp/company-os-provider-broker");
        let (program, args) = harness
            .launch_command()
            .expect("OpenRouter card must resolve through the broker");

        assert_eq!(program, PathBuf::from("/tmp/company-os-provider-broker"));
        assert_eq!(
            args,
            vec![
                "--provider".to_owned(),
                "omp".to_owned(),
                "--protocol".to_owned(),
                "acp".to_owned(),
            ]
        );
        assert!(
            prepare_session_prompt(
                HarnessId::OpenRouter,
                true,
                openrouter_spec().prompt_transform,
                None,
                "Call company_os_health",
            )
            .starts_with("Company OS tool-name bridge for Oh My Pi:")
        );
        assert_eq!(
            canonical_openrouter_model_for_omp("openrouter/free"),
            "openrouter/free"
        );
        assert_eq!(
            canonical_openrouter_model_for_omp("openrouter/openrouter/free"),
            "openrouter/openrouter/free"
        );
        let fallback = crate::governed_catalog::openrouter_via_omp_catalog(Vec::new());
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "openrouter/openrouter/free");
    }

    #[test]
    fn governed_openrouter_catalog_keeps_free_router_and_deduplicates_free_discovery() {
        let models = governed_catalog(
            HarnessId::OpenRouter,
            vec![
                Model {
                    id: "z/free-model:free".into(),
                    label: "Z Free".into(),
                    description: Some("remote description".into()),
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
                crate::governed_catalog::free_router_model("remote duplicate"),
                Model {
                    id: "z/free-model:free".into(),
                    label: "duplicate".into(),
                    description: None,
                    reasoning_levels: Vec::new(),
                    options: Vec::new(),
                    readiness: Default::default(),
                },
            ],
        );

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "openrouter/free");
        assert_eq!(models[1].id, "z/free-model:free");
        assert!(
            models[1]
                .description
                .as_deref()
                .is_some_and(|description| description.contains("Company OS"))
        );
    }

    #[test]
    fn governed_broker_rejects_a_non_allowlisted_executable() {
        let error = AcpHarness::governed(HarnessId::ClaudeCode)
            .expect("Claude has a governed lane")
            .with_executable("/tmp/not-a-company-os-broker")
            .launch_command()
            .expect_err("governed providers must use the named broker contract");
        assert!(matches!(error, HarnessError::NotInstalled(_)));
    }

    #[tokio::test]
    async fn governed_discovery_does_not_require_a_runtime_grant() {
        let harness = AcpHarness::governed(HarnessId::ClaudeCode)
            .expect("Claude has a governed lane")
            .with_executable("/tmp/company-os-provider-broker");

        assert!(harness.commands().await.unwrap().is_empty());
        assert!(!harness.models().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn governed_turn_withholds_completion_when_its_receipt_cannot_be_written() {
        let runtime = GovernedRuntime {
            device_issued_task_binding: false,
            grant_file: None,
            renewal: None,
            renewal_retry_at: None,
            binding: CompanyOsBinding {
                api_base: "http://127.0.0.1:0".into(),
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal_token: "principal-secret".into(),
                api_bearer_token: "api-secret".into(),
                run_capability_verifying_key: vec![0; 32],
            },
            grant: CompanyOsRuntimeGrant {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                provider: "omp".into(),
                host_model_binding: test_host_model_binding("omp", "openai-codex/gpt-5.5"),
                run_id: "00000000-0000-4000-8000-000000000002".into(),
                policy_version: Some("allow-v1".into()),
                signed_payload: "signed-payload".into(),
                signature: "signed-signature".into(),
                mcp_tools: vec!["company_os_health".into()],
                workspace_roots: vec!["/workspace".into()],
                command_prefixes: vec!["git status".into()],
                egress_domains: vec!["localhost".into()],
                allow_subagents: false,
                risk_ceiling: 0.65,
                expires_at_unix: i64::MAX,
            },
            broker_executable: PathBuf::from("/tmp/company-os-provider-broker"),
        };

        let mut turn_sequence = 0;
        let (status, error, receipt_failed) = governed_turn_outcome(
            Some(&runtime),
            DoneStatus::Completed,
            None,
            &mut turn_sequence,
            &TurnReceiptEvidence::default(),
            None,
            None,
        )
        .await;

        assert_eq!(status, DoneStatus::Errored);
        assert!(receipt_failed);
        assert!(
            error
                .as_deref()
                .is_some_and(|message| message.contains("Company OS turn receipt failed"))
        );
    }

    #[test]
    fn mcp_audit_cursor_receipts_only_new_exact_tool_names() {
        use std::io::Write as _;
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().expect("tempdir");
        let run_id = "00000000-0000-4000-8000-000000000002";
        let path = root.path().join(format!("{run_id}.mcp.jsonl"));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("audit file");
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("secure audit mode");
        writeln!(
            file,
            r#"{{"schema":"hsm.company_os.mcp_call_audit.v1","run_id":"{run_id}","tool":"company_os_health"}}"#
        )
        .expect("first audit event");
        file.flush().expect("flush first event");

        let mut cursor = McpCallAuditCursor::new(path, run_id.to_owned());
        let mut first = TurnReceiptEvidence::default();
        cursor.observe(&mut first).expect("first turn evidence");
        assert_eq!(
            serde_json::from_str::<Value>(&first.summary()).unwrap()["mcp_tools"],
            json!(["company-os:company_os_health"])
        );

        writeln!(
            file,
            r#"{{"schema":"hsm.company_os.mcp_call_audit.v1","run_id":"{run_id}","tool":"company_os_dashboard"}}"#
        )
        .expect("second audit event");
        file.flush().expect("flush second event");
        let mut second = TurnReceiptEvidence::default();
        cursor.observe(&mut second).expect("second turn evidence");
        assert_eq!(
            serde_json::from_str::<Value>(&second.summary()).unwrap()["mcp_tools"],
            json!(["company-os:company_os_dashboard"])
        );
    }

    #[test]
    fn successful_session_cannot_end_green_after_terminal_settlement_failure() {
        let events = terminal_settlement_failure_events("success", "HTTP 500");

        assert!(matches!(
            events.as_slice(),
            [
                AgentEvent::Error { message },
                AgentEvent::Done {
                    status: DoneStatus::Errored,
                    error: Some(error),
                    ..
                }
            ] if message.contains("HTTP 500") && error == "Company OS runtime settlement failed"
        ));
    }

    #[test]
    fn steering_capability_reads_initialize_meta() {
        assert!(steering_supported(&json!({
            "protocolVersion": 1,
            "_meta": { "steering": { "supported": true } },
        })));
        assert!(!steering_supported(&json!({ "protocolVersion": 1 })));
        assert!(!steering_supported(&json!({
            "_meta": { "steering": { "supported": false } },
        })));
    }

    #[test]
    fn governed_model_warrant_requires_an_exact_advertised_identity() {
        let response = json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "claude-sonnet-5",
                "options": [
                    { "value": "claude-sonnet-5" },
                    { "value": "claude-opus-5" },
                    { "value": "claude-opus-5[1m]" }
                ]
            }]
        });
        let no_options = serde_json::Map::new();
        assert_eq!(
            exact_model_config_warrant(&response, "claude-opus-5", &no_options),
            Some(("model".into(), json!({ "value": "claude-opus-5" }), false))
        );
        assert!(
            exact_model_config_warrant(&response, "claude-opus-9", &no_options).is_none(),
            "a family match must not warrant a different receipted model"
        );

        let mut long_context = serde_json::Map::new();
        long_context.insert("contextWindow".into(), Value::String("1m".into()));
        assert_eq!(
            exact_model_config_warrant(&response, "claude-opus-5", &long_context),
            Some((
                "model".into(),
                json!({ "value": "claude-opus-5[1m]" }),
                false
            ))
        );

        // A model the agent advertises only as its large-context variant
        // (Claude Code lists `claude-fable-5[1m]` with no bare row) still
        // warrants: same receipted model, larger window — not a fallback.
        let variant_only = json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "default",
                "options": [
                    { "value": "default" },
                    { "value": "opus[1m]" },
                    { "value": "claude-fable-5[1m]" },
                    { "value": "sonnet" }
                ]
            }]
        });
        assert_eq!(
            exact_model_config_warrant(&variant_only, "claude-fable-5", &no_options),
            Some((
                "model".into(),
                json!({ "value": "claude-fable-5[1m]" }),
                false
            ))
        );
        assert!(
            exact_model_config_warrant(&variant_only, "claude-nova-1", &no_options).is_none(),
            "an unadvertised model must still be refused"
        );
    }

    #[test]
    fn live_run_renewal_retries_transient_failures_only_before_expiry() {
        for temporary in [
            "Company OS runtime renewal is temporarily unavailable",
            "Company OS authorization check failed: connection refused",
            "Company OS authorization check returned HTTP 503",
            "Company OS access renewal is temporarily unavailable (HTTP 429)",
            "Company OS device key is temporarily unavailable; unlock this Mac and retry",
        ] {
            assert_eq!(
                runtime_renewal_retry_after(temporary, 900, 780),
                Some(Duration::from_secs(15)),
                "temporary outage must preserve live authority"
            );
            assert_eq!(
                runtime_renewal_retry_after(temporary, 900, 897),
                Some(Duration::from_secs(3)),
                "retry cannot extend past the signed expiry"
            );
            assert_eq!(
                runtime_renewal_retry_after(temporary, 900, 900),
                None,
                "expired authority must fail closed"
            );
        }
        for refusal in [
            "This device is no longer authorized for the selected company",
            "Company OS rejected the principal authorization",
            "Company OS authorization check returned HTTP 403",
            "Company OS runtime renewal contradicts the admitted run",
            "Update and restart Company OS to renew desktop run authority",
        ] {
            assert_eq!(
                runtime_renewal_retry_after(refusal, 900, 780),
                None,
                "revocation or incompatible authority must never be retried"
            );
        }
    }

    #[test]
    fn empty_provider_turn_fails_loudly_instead_of_ending_green() {
        let settled = Ok(json!({ "stopReason": "end_turn" }));
        // A turn that streamed output completes normally.
        let (status, error, _) = stop_outcome(&settled, false, true, true);
        assert_eq!(status, DoneStatus::Completed);
        assert!(error.is_none());
        // The same settlement with zero visible events is an error the user
        // can act on, not a silent green end.
        let (status, error, class) = stop_outcome(&settled, false, false, true);
        assert_eq!(status, DoneStatus::Errored);
        assert!(error.unwrap().contains("without producing any output"));
        assert_eq!(class, Some(ProviderErrorClass::Other));
        // Interruption and refusal keep their own outcomes regardless.
        let (status, ..) = stop_outcome(&settled, true, false, true);
        assert_eq!(status, DoneStatus::Interrupted);
        let refused = Ok(json!({ "stopReason": "refusal" }));
        let (status, error, _) = stop_outcome(&refused, false, false, true);
        assert_eq!(status, DoneStatus::Errored);
        assert!(error.unwrap().contains("refused"));
        // Direct (ungoverned) adapters may legitimately end with an empty
        // reply; only governed runs require visible output.
        let (status, error, class) = stop_outcome(&settled, false, false, false);
        assert_eq!(status, DoneStatus::Completed);
        assert!(error.is_none());
        assert!(class.is_none());
    }

    #[test]
    fn streamed_tool_input_refines_the_observed_action_until_authorization() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "company".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "claude-code".into(),
            host_model_binding: test_host_model_binding("claude-code", "claude-fable-5"),
            run_id: "00000000-0000-0000-0000-000000000001".into(),
            policy_version: Some("v1".into()),
            signed_payload: "signed-payload".into(),
            signature: "signed-signature".into(),
            mcp_tools: vec![],
            workspace_roots: vec!["/tmp".into()],
            command_prefixes: vec![],
            egress_domains: vec![],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let partial = ToolCall::ReadFile {
            path: String::new(),
        };
        let complete = ToolCall::ReadFile {
            path: "/tmp/notes.md".into(),
        };
        // tool_call arrives with a streaming (partial) input, then
        // tool_call_update completes it: the refinement must be accepted…
        record_observed_native_action(
            &grant,
            NativeActionContract::PermissionMediated,
            &ledger,
            "call-stream",
            partial,
        )
        .unwrap();
        record_observed_native_action(
            &grant,
            NativeActionContract::PermissionMediated,
            &ledger,
            "call-stream",
            complete.clone(),
        )
        .unwrap();
        // …authorization binds to the final shape…
        begin_native_action_authorization(&ledger, "call-stream", &complete).unwrap();
        // …and after that the shape is frozen again.
        let substituted = ToolCall::ReadFile {
            path: "/etc/passwd".into(),
        };
        assert!(
            record_observed_native_action(
                &grant,
                NativeActionContract::PermissionMediated,
                &ledger,
                "call-stream",
                substituted,
            )
            .is_err(),
            "post-authorization substitution must still be refused"
        );
    }

    #[test]
    fn turn_receipt_tracks_visible_output() {
        let mut receipt = TurnReceiptEvidence::default();
        assert!(!receipt.saw_output);
        receipt.observe_event(&AgentEvent::ReasoningDelta {
            text: "thinking".into(),
        });
        assert!(
            !receipt.saw_output,
            "reasoning alone is not a visible answer"
        );
        receipt.observe_event(&AgentEvent::TextDelta {
            text: String::new(),
        });
        assert!(!receipt.saw_output, "an empty delta is not output");
        receipt.observe_event(&AgentEvent::TextDelta { text: "hi".into() });
        assert!(receipt.saw_output);
        let mut tool_turn = TurnReceiptEvidence::default();
        tool_turn.observe_event(&AgentEvent::ToolCall {
            id: "t1".into(),
            call: ToolCall::ReadFile {
                path: "/tmp/x".into(),
            },
        });
        assert!(tool_turn.saw_output, "tool activity counts as output");
    }

    #[test]
    fn config_option_sets_map_model_effort_and_model_options() {
        let response = json!({
            "sessionId": "s-1",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-sonnet-5",
                    "options": [
                        { "value": "claude-sonnet-5", "name": "Sonnet 5" },
                        { "value": "claude-opus-5", "name": "Opus 5" },
                        { "value": "claude-opus-5[1m]", "name": "Opus 5 (1M)" },
                    ],
                },
                {
                    "id": "effort",
                    "name": "Reasoning effort",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "high",
                    "options": [
                        { "value": "low", "name": "Low" },
                        { "value": "medium", "name": "Medium" },
                        { "value": "high", "name": "High" },
                        { "value": "max", "name": "Max" },
                    ],
                },
                {
                    "id": "fast_mode",
                    "name": "Fast mode",
                    "category": "model_config",
                    "type": "boolean",
                    "currentValue": false,
                },
            ],
        });
        let no_opts = serde_json::Map::new();
        // Model switch + effort preference list; fastMode untouched without a
        // model-option selection.
        assert_eq!(
            config_option_sets(&response, Some("claude-opus-5"), &["medium"], &no_opts),
            vec![
                ("model".to_owned(), json!({ "value": "claude-opus-5" })),
                ("effort".to_owned(), json!({ "value": "medium" })),
            ]
        );
        // Effort preference order: first ADVERTISED candidate wins.
        assert_eq!(
            config_option_sets(&response, None, &["xhigh", "max"], &no_opts),
            vec![("effort".to_owned(), json!({ "value": "max" }))]
        );
        // contextWindow=1m composes the [1m] model id; fastMode=on matches the
        // boolean option across naming styles (fastMode vs fast_mode).
        let mut opts = serde_json::Map::new();
        opts.insert("contextWindow".into(), json!("1m"));
        opts.insert("fastMode".into(), json!("on"));
        assert_eq!(
            config_option_sets(&response, Some("claude-opus-5"), &["high"], &opts),
            vec![
                ("model".to_owned(), json!({ "value": "claude-opus-5[1m]" })),
                (
                    "fast_mode".to_owned(),
                    json!({ "type": "boolean", "value": true })
                ),
            ]
        );
        // Already-current values and unadvertised models set nothing.
        assert_eq!(
            config_option_sets(&response, Some("claude-sonnet-5"), &["high"], &no_opts),
            Vec::new()
        );
        assert_eq!(
            config_option_sets(&response, Some("gpt-5.6-sol"), &[], &no_opts),
            Vec::new()
        );
        // No configOptions advertised → nothing to set.
        assert_eq!(
            config_option_sets(&json!({"sessionId": "s"}), Some("x"), &["high"], &no_opts),
            Vec::new()
        );
    }

    #[test]
    fn first_class_models_use_session_set_model_without_config_option() {
        let response = json!({
            "models": {
                "currentModelId": "grok-4.6",
                "availableModels": [
                    { "modelId": "grok-4.6", "name": "Grok 4.6" },
                    { "modelId": "grok-4.5", "name": "Grok 4.5" },
                ],
            },
        });
        assert_eq!(
            first_class_model_change(&response, Some("grok-4.5")).unwrap(),
            Some("grok-4.5".into())
        );
        assert_eq!(
            first_class_model_change(&response, Some("grok-4.6")).unwrap(),
            None
        );
        assert!(first_class_model_change(&response, Some("unknown")).is_err());
    }

    #[test]
    fn model_config_option_takes_precedence_over_legacy_models_state() {
        let response = json!({
            "models": {
                "currentModelId": "gpt-5.6-sol low",
                "availableModels": [
                    { "modelId": "gpt-5.6-sol low", "name": "GPT-5.6-Sol (low)" },
                ],
            },
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "gpt-5.6-sol",
                "options": [
                    { "value": "gpt-5.6-sol", "name": "GPT-5.6-Sol" },
                    { "value": "gpt-5.6-terra", "name": "GPT-5.6-Terra" },
                ],
            }],
        });
        assert_eq!(
            first_class_model_change(&response, Some("gpt-5.6-terra")).unwrap(),
            None
        );
    }

    #[test]
    fn models_prefer_the_model_config_option_over_legacy_available_models() {
        // codex-acp shape: the legacy models state enumerates model × effort,
        // the config options carry base ids + a separate thought_level select.
        let response = json!({
            "sessionId": "s-1",
            "models": {
                "currentModelId": "gpt-5.6-sol low",
                "availableModels": [
                    { "modelId": "gpt-5.6-sol low", "name": "GPT-5.6-Sol (low)" },
                    { "modelId": "gpt-5.6-sol medium", "name": "GPT-5.6-Sol (medium)" },
                    { "modelId": "gpt-5.6-terra low", "name": "GPT-5.6-Terra (low)" },
                ],
            },
            "configOptions": [
                {
                    "id": "mode",
                    "name": "Mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "agent",
                    "options": [
                        { "value": "read-only", "name": "Read Only" },
                        { "value": "agent", "name": "Agent" },
                        { "value": "agent-full-access", "name": "Agent (full access)" },
                    ],
                },
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "gpt-5.6-sol",
                    "options": [
                        { "value": "gpt-5.6-sol", "name": "GPT-5.6-Sol", "description": "Frontier" },
                        { "value": "gpt-5.6-terra", "name": "GPT-5.6-Terra" },
                    ],
                },
                {
                    "id": "reasoning_effort",
                    "name": "Reasoning effort",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "medium",
                    "options": [
                        { "value": "low", "name": "Low" },
                        { "value": "medium", "name": "Medium" },
                        { "value": "high", "name": "High" },
                    ],
                },
                {
                    "id": "fast-mode",
                    "name": "Fast mode",
                    "category": "model_config",
                    "type": "select",
                    "currentValue": "off",
                    "options": [
                        { "value": "off", "name": "Off" },
                        { "value": "on", "name": "On" },
                    ],
                },
            ],
        });
        let models = models_from_session(&response, &crate::codex::catalog::static_models());
        // Two base models — never one row per effort variant.
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["gpt-5.6-sol", "gpt-5.6-terra"]
        );
        // Catalog match keeps the curated per-model ladder; wire wins on
        // label/description.
        assert_eq!(models[0].label, "GPT-5.6-Sol");
        assert_eq!(models[0].description.as_deref(), Some("Frontier"));
        assert!(models[0].reasoning_levels.contains(&ReasoningLevel::Ultra));
        // Wire config options become traits; mode/model/thought_level do not.
        assert_eq!(
            models[0]
                .options
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>(),
            vec!["fast-mode"]
        );
        assert_eq!(models[0].options[0].default_choice, "off");
    }

    #[test]
    fn model_1m_variants_collapse_into_a_context_window_trait() {
        let response = json!({
            "sessionId": "s-1",
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "claude-sonnet-5",
                    "options": [
                        { "value": "claude-sonnet-5", "name": "Sonnet 5" },
                        { "value": "claude-sonnet-5[1m]", "name": "Sonnet 5 (1M)" },
                        // SDK-id hint spelling collapses too.
                        { "value": "claude-opus-4-6", "name": "Opus 4.6" },
                        { "value": "claude-opus-4-6-1m", "name": "Opus 4.6 (1M)" },
                        { "value": "claude-haiku-4-5", "name": "Haiku 4.5" },
                    ],
                },
            ],
        });
        let models = models_from_session(&response, &[]);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["claude-sonnet-5", "claude-opus-4-6", "claude-haiku-4-5"]
        );
        assert!(models[0].options.iter().any(|o| o.id == "contextWindow"));
        assert!(models[1].options.iter().any(|o| o.id == "contextWindow"));
        assert!(models[2].options.is_empty());
    }

    #[test]
    fn default_alias_drops_and_orphan_1m_variants_fold_to_their_base() {
        // The real claude adapter advertises a `default` alias row plus
        // `opus[1m]` with NO bare `opus` (the CLI pins the 1M window).
        // Both made the picker read like a settings dump (user report):
        // `default` duplicates a real model, and the orphan 1M variant now
        // presents AS its base model with the Context Window trait pinned
        // to 1M.
        let response = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "claude-fable-5[1m]",
                "options": [
                    { "value": "default", "name": "Default (recommended)" },
                    { "value": "opus[1m]", "name": "Opus (1M context)" },
                    { "value": "claude-fable-5[1m]", "name": "Fable 5" },
                    { "value": "sonnet", "name": "Sonnet" },
                    { "value": "haiku", "name": "Haiku" },
                ],
            }],
        });
        let models = models_from_session(&response, &[]);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["opus", "claude-fable-5", "sonnet", "haiku"]
        );
        // The folded rows keep a de-parenthesized wire name (no catalog
        // here) and carry the 1M-pinned window trait.
        assert_eq!(models[0].label, "Opus");
        let window = models[0].options.iter().find(|o| o.id == "contextWindow");
        assert_eq!(window.map(|o| o.default_choice.as_str()), Some("1m"));
        assert!(
            models[1]
                .options
                .iter()
                .any(|o| o.id == "contextWindow" && o.default_choice == "1m")
        );
        // The bare aliases stay untouched.
        assert!(models[2].options.is_empty());
        assert!(models[3].options.is_empty());
    }

    #[test]
    fn claude_aliases_enrich_from_the_curated_catalog() {
        // Same wire shape, WITH the claude catalog: bare aliases pick up the
        // flagship row's curated label/description/ladder, versioned ids
        // keep their wire name.
        let response = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "default",
                "options": [
                    { "value": "default", "name": "Default (recommended)" },
                    { "value": "opus[1m]", "name": "Opus (1M context)" },
                    { "value": "fable", "name": "Fable" },
                    { "value": "sonnet", "name": "Sonnet" },
                    { "value": "haiku", "name": "Haiku" },
                ],
            }],
        });
        let models = models_from_session(&response, &crate::claude::catalog::static_models());
        assert_eq!(
            models.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            vec!["Opus 5.5", "Fable 5.1", "Sonnet 5", "Haiku 4.5"]
        );
        // The alias rows carry the catalog's per-model ladders.
        assert!(
            models[1]
                .reasoning_levels
                .contains(&ReasoningLevel::Ultracode)
        );
        assert!(models[3].reasoning_levels.is_empty());
        // Versioned ids never fuzzy-match: a foreign id passes through.
        let foreign = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "model", "category": "model", "type": "select",
                "options": [{ "value": "claude-opus-9-mini", "name": "Opus 9 Mini" }],
            }],
        });
        let models = models_from_session(&foreign, &crate::claude::catalog::static_models());
        assert_eq!(models[0].label, "Opus 9 Mini");
    }

    #[test]
    fn models_fall_back_to_legacy_state_with_catalog_options() {
        let response = json!({
            "sessionId": "s-1",
            "models": {
                "availableModels": [
                    { "modelId": "gpt-5.6-sol", "name": "GPT-5.6-Sol" },
                    { "modelId": "gpt-x", "name": "GPT-X" },
                ],
            },
        });
        let models = models_from_session(&response, &crate::codex::catalog::static_models());
        assert_eq!(models.len(), 2);
        // Catalog-matched id keeps the curated options on the legacy path…
        assert!(models[0].options.iter().any(|o| o.id == "serviceTier"));
        // …unknown ids get none.
        assert!(models[1].options.is_empty());
    }

    /// `cursor/ask_question` carries several questions at once, each with its
    /// own labelled options — the round trip must answer with OPTION IDS,
    /// keyed by cursor's wire ids, not the labels zeron showed the user.
    #[test]
    fn cursor_questions_round_trip_labels_back_to_option_ids() {
        let asked = cursor_questions(&json!({
            "toolCallId": "call_123",
            "title": "Need input",
            "questions": [
                {
                    "id": "q1",
                    "prompt": "Which mode?",
                    "options": [
                        { "id": "agent", "label": "Agent" },
                        { "id": "plan", "label": "Plan" },
                    ],
                },
                {
                    "id": "q2",
                    "prompt": "Which targets?",
                    "options": [
                        { "id": "ios", "label": "iOS" },
                        { "id": "mac", "label": "macOS" },
                    ],
                    "allowMultiple": true,
                },
                // No options: unanswerable, so it never reaches the user.
                { "id": "q3", "prompt": "Anything else?" },
            ],
        }));
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0].question.header, "Need input");
        assert_eq!(asked[0].question.question, "Which mode?");
        assert_eq!(asked[0].question.options, vec!["Agent", "Plan"]);
        assert!(!asked[0].question.multi_select);
        assert!(asked[1].question.multi_select);
        // Cursor's repeatable ids never leak into zeron's question ids.
        assert_ne!(asked[0].question.id, "q1");

        let answers = vec![
            UserInputAnswer {
                question_id: asked[0].question.id.clone(),
                labels: vec!["Plan".into()],
            },
            UserInputAnswer {
                question_id: asked[1].question.id.clone(),
                labels: vec!["iOS".into(), "macOS".into()],
            },
        ];
        assert_eq!(
            cursor_answer_outcome(&asked, &answers),
            json!({
                "outcome": {
                    "outcome": "answered",
                    "answers": [
                        { "questionId": "q1", "selectedOptionIds": ["plan"] },
                        { "questionId": "q2", "selectedOptionIds": ["ios", "mac"] },
                    ],
                }
            })
        );
    }

    /// A dropped resolver (or labels from a stale panel) must unblock the
    /// agent as `cancelled` — never a silent pick of some default option.
    #[test]
    fn cursor_answers_degrade_to_cancelled_not_a_silent_pick() {
        let asked = cursor_questions(&json!({
            "questions": [{
                "id": "q1",
                "prompt": "Ship it?",
                "options": [{ "id": "yes", "label": "Yes" }],
            }],
        }));
        let cancelled = json!({ "outcome": { "outcome": "cancelled" } });
        assert_eq!(cursor_answer_outcome(&asked, &[]), cancelled);
        let stale = vec![UserInputAnswer {
            question_id: asked[0].question.id.clone(),
            labels: vec!["Maybe".into()],
        }];
        assert_eq!(cursor_answer_outcome(&asked, &stale), cancelled);
    }

    /// Cursor's todo-bearing extension methods render as chips with stable
    /// ids, so a stream of updates refreshes one chip instead of stacking.
    #[test]
    fn cursor_todo_notifications_map_to_stable_chips() {
        let todos = json!({
            "toolCallId": "call_125",
            "merge": true,
            "todos": [
                { "id": "1", "content": "Set up project", "status": "completed" },
                { "id": "2", "content": "Add auth", "status": "in_progress" },
            ],
        });
        let chip_id = |events: &[AgentEvent]| match &events[0] {
            AgentEvent::ToolCall { id, .. } => id.clone(),
            other => panic!("expected a tool call, got {other:?}"),
        };
        let updated = cursor_notification_events(CURSOR_UPDATE_TODOS, &todos);
        assert_eq!(chip_id(&updated), CURSOR_TODOS_CHIP);
        assert_eq!(
            updated[0],
            AgentEvent::ToolCall {
                id: CURSOR_TODOS_CHIP.into(),
                call: ToolCall::Todo {
                    items: vec![
                        TodoItem {
                            text: "Set up project".into(),
                            done: true,
                            status: None,
                        },
                        TodoItem {
                            text: "Add auth".into(),
                            done: false,
                            status: None,
                        },
                    ]
                },
            }
        );
        // A plan lands on its own chip, so the two never overwrite each other.
        let planned = cursor_notification_events(CURSOR_CREATE_PLAN, &todos);
        assert_eq!(chip_id(&planned), CURSOR_PLAN_CHIP);
        // Everything else is noise zeron has nothing to render for.
        assert!(cursor_notification_events(CURSOR_TASK, &todos).is_empty());
        assert!(cursor_notification_events(CURSOR_GENERATE_IMAGE, &todos).is_empty());
        assert!(cursor_notification_events("cursor/unknown", &todos).is_empty());
    }

    #[test]
    fn governed_openrouter_company_os_events_are_typed_mcp_calls() {
        let mut subagents = SubagentObserver::Devin(DevinTracker::default());
        let started = session_update_events(
            "session/update",
            &json!({
                "sessionId": "s-1",
                "update": {
                    "sessionUpdate": "company_os_event",
                    "event": {
                        "type": "tool_started",
                        "kind": "mcp",
                        "server": "company-os",
                        "tool": "company_os_health",
                        "call_id": "call-1",
                        "input": {"scope": "summary"},
                    }
                }
            }),
            "s-1",
            HarnessId::OpenRouter,
            &mut subagents,
        );
        assert_eq!(
            started,
            vec![AgentEvent::ToolCall {
                id: "call-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: Some(json!({"scope": "summary"})),
                },
            }]
        );
        assert_eq!(
            session_update_events(
                "session/update",
                &json!({
                    "sessionId": "s-1",
                    "update": {
                        "sessionUpdate": "company_os_event",
                        "event": {
                            "type": "tool_started",
                            "kind": "mcp",
                            "server": "company-os",
                            "tool": "company_os_health",
                            "call_id": "call-1",
                            "input": {"scope": "summary"},
                        }
                    }
                }),
                "s-1",
                HarnessId::CompanyOs,
                &mut subagents,
            ),
            started
        );

        let completed = session_update_events(
            "session/update",
            &json!({
                "sessionId": "s-1",
                "update": {
                    "sessionUpdate": "company_os_event",
                    "event": {
                        "type": "tool_completed",
                        "kind": "mcp",
                        "call_id": "call-1",
                        "success": true,
                        "output": "ok",
                    }
                }
            }),
            "s-1",
            HarnessId::OpenRouter,
            &mut subagents,
        );
        assert_eq!(
            completed,
            vec![AgentEvent::ToolResult {
                id: "call-1".into(),
                is_error: false,
                output: Some("ok".into()),
                diff: None,
            }]
        );
        assert_eq!(
            session_update_events(
                "session/update",
                &json!({
                    "sessionId": "s-1",
                    "update": {
                        "sessionUpdate": "company_os_event",
                        "event": {
                            "type": "tool_completed",
                            "kind": "mcp",
                            "call_id": "call-1",
                            "success": true,
                            "output": "ok",
                        }
                    }
                }),
                "s-1",
                HarnessId::CompanyOs,
                &mut subagents,
            ),
            completed
        );
    }

    /// The Cursor slot drives `cursor-agent acp` directly — no adapter
    /// package — and opts into the parameterized model picker.
    #[test]
    fn cursor_spec_targets_the_native_acp_server() {
        let spec = cursor_spec();
        assert_eq!(spec.id, HarnessId::Cursor);
        assert_eq!(spec.display_name, "Cursor");
        assert_eq!(spec.executable, "cursor-agent");
        assert_eq!(spec.args, &["acp"]);
        assert!(spec.npm_package.is_none());
        assert_eq!(spec.steering_mode, SteeringMode::TurnBoundary);
        assert!(spec.reasoning_levels.is_empty());
        assert!(
            (spec.models)()
                .iter()
                .all(|m| m.reasoning_levels.is_empty())
        );
        let auto = (spec.models)()
            .into_iter()
            .find(|m| m.id == "auto-smart")
            .expect("static Auto");
        assert!(auto.options.iter().any(|o| o.id == "optimize_for"));
        assert_eq!(
            (spec.effort_values)(Some(ReasoningLevel::Low), None),
            vec!["low"]
        );
        assert_eq!(
            initialize_params(HarnessId::Cursor)["clientCapabilities"]["_meta"]["parameterizedModelPicker"],
            json!(true)
        );
        assert!(
            initialize_params(HarnessId::Grok)["clientCapabilities"]
                .get("_meta")
                .is_none()
        );
    }

    /// Oh My Pi ships its ACP server in the `omp` executable itself.
    #[test]
    fn omp_spec_targets_the_native_acp_server() {
        let spec = omp_spec();
        assert_eq!(spec.id, HarnessId::Omp);
        assert_eq!(spec.display_name, "Oh My Pi");
        assert_eq!(spec.executable, "omp");
        assert_eq!(spec.cli_executable, "omp");
        assert_eq!(spec.env_override, "OMP_ACP_EXECUTABLE");
        assert_eq!(spec.args, &["acp"]);
        assert!(spec.npm_package.is_none());
        assert_eq!(spec.steering_mode, SteeringMode::TurnBoundary);
        assert_eq!(
            spec.reasoning_levels,
            &[
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
            ]
        );
        let models = (spec.models)();
        assert_eq!(
            models.first().map(|model| model.id.as_str()),
            Some("openrouter/openrouter/free")
        );
        assert!(
            models
                .iter()
                .any(|model| model.id == "openai-codex/gpt-5.5")
        );
        assert!(
            models
                .iter()
                .any(|model| model.id == "openai-codex/gpt-5.4-mini")
        );
        assert!(
            models
                .iter()
                .any(|model| model.id.starts_with("anthropic/"))
        );
        assert!(models.iter().all(|model| model.id != "default"));
    }

    #[test]
    fn omp_model_config_selects_a_provider_qualified_codex_model() {
        let response = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "openai-codex/gpt-5.4",
                "options": [
                    { "value": "openai-codex/gpt-5.4" },
                    { "value": "openai-codex/gpt-5.5" }
                ]
            }]
        });
        assert_eq!(
            config_option_sets(
                &response,
                Some("openai-codex/gpt-5.5"),
                &[],
                &serde_json::Map::new()
            ),
            vec![(
                "model".to_owned(),
                json!({ "value": "openai-codex/gpt-5.5" })
            )]
        );
    }

    #[test]
    fn governed_pi_catalog_uses_exact_free_provider_qualified_models() {
        let models = governed_catalog(
            HarnessId::Pi,
            vec![Model {
                id: "example/model:free".into(),
                label: "Example Free".into(),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            }],
        );
        assert_eq!(models[0].id, "openrouter/openrouter/free");
        assert_eq!(models[1].id, "openrouter/example/model:free");
        assert!(models.iter().all(|model| model.id != "default"));
        assert!(
            models
                .iter()
                .any(|model| model.id == "openai-codex/gpt-5.5")
        );
        assert!(
            models
                .iter()
                .any(|model| model.id == "anthropic/claude-opus-4-7")
        );
        assert!(models.iter().all(|model| {
            model.id.starts_with("openrouter/")
                || model.id.starts_with("openai-codex/")
                || model.id.starts_with("anthropic/")
        }));

        let response = json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "openrouter/moonshotai/kimi-k2.6",
                "options": [
                    { "value": "openrouter/moonshotai/kimi-k2.6" },
                    { "value": "openrouter/stealth/ox-alpha" }
                ]
            }]
        });
        assert_eq!(
            config_option_sets(
                &response,
                Some("openrouter/stealth/ox-alpha"),
                &[],
                &serde_json::Map::new()
            ),
            vec![(
                "model".to_owned(),
                json!({ "value": "openrouter/stealth/ox-alpha" })
            )]
        );
    }

    #[test]
    fn governed_picker_shows_verified_tenant_and_blocks_missing_authority() {
        let model = Model {
            id: "openrouter/stealth/ox-alpha".into(),
            label: "Ox Alpha".into(),
            description: Some("OpenRouter".into()),
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: ModelReadiness::Ready,
        };
        let authorization = VerifiedCompanyAuthorization {
            company_id: "083b7e62-ff0b-47aa-9c89-bf9e09ffd883".into(),
            principal: "codex-host".into(),
            scopes: "company_os:tasks".into(),
            role: "worker".into(),
        };
        let verified = decorate_company_tenant_context(
            vec![model.clone()],
            Ok((authorization, "Gestion Velora Inc.".into())),
        );
        assert!(
            verified[0]
                .description
                .as_deref()
                .is_some_and(|value| value.contains("Working in: Gestion Velora Inc."))
        );
        assert!(verified[0].readiness.selectable());

        let refused = decorate_company_tenant_context(
            vec![model],
            Err("Company OS rejected the principal authorization".into()),
        );
        assert!(!refused[0].readiness.selectable());
        assert!(
            refused[0]
                .readiness
                .message()
                .is_some_and(|value| value.contains("tenant authorization unavailable"))
        );
    }

    #[test]
    fn governed_picker_treats_temporary_company_os_transport_failure_as_retryable() {
        let model = Model {
            id: "openai-codex/gpt-5.6-sol".into(),
            label: "GPT-5.6-Sol".into(),
            description: Some("Codex".into()),
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: ModelReadiness::Ready,
        };

        let unavailable = decorate_company_tenant_context(
            vec![model],
            Err("Company OS authorization check failed: error sending request for url (http://127.0.0.1:3847/api/company/companies/example/work-packages/principal-session)".into()),
        );

        assert!(unavailable[0].readiness.selectable());
        assert!(matches!(
            unavailable[0].readiness,
            ModelReadiness::Unknown { .. }
        ));
        assert!(
            unavailable[0]
                .readiness
                .message()
                .is_some_and(|value| value.contains("temporarily unavailable"))
        );
        assert!(
            unavailable[0]
                .description
                .as_deref()
                .is_some_and(|value| value.contains("temporarily unavailable"))
        );
    }

    #[test]
    fn governed_picker_requires_authorization_for_a_revoked_device() {
        let model = Model {
            id: "openai-codex/gpt-5.6-sol".into(),
            label: "GPT-5.6-Sol".into(),
            description: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: ModelReadiness::Ready,
        };
        let models = decorate_company_tenant_context(
            vec![model],
            Err("This device is no longer authorized for the selected company".into()),
        );
        assert!(
            matches!(models[0].readiness, ModelReadiness::LoginRequired { .. }),
            "a revoked device needs authorization rather than a temporary retry"
        );
        assert!(!models[0].readiness.selectable());
    }

    #[test]
    fn cursor_mode_trait_wins_over_no_prompt_fallback() {
        let cursor = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "mode",
                "category": "mode",
                "type": "select",
                "currentValue": "agent",
                "options": [
                    { "value": "agent" },
                    { "value": "plan" },
                    { "value": "ask" },
                ],
            }, {
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "example[reasoning_effort=high]",
                "options": [
                    { "value": "example[reasoning_effort=high]" },
                    { "value": "example-low[]" },
                    { "value": "example-medium[]" },
                ],
            }],
        });
        let mut opts = serde_json::Map::new();
        opts.insert("mode".into(), json!("plan"));
        assert_eq!(
            config_option_sets(&cursor, None, &[], &opts),
            vec![("mode".to_owned(), json!({ "value": "plan" }))]
        );
        // Reasoning Low switches the effort family to the -low sibling.
        assert_eq!(
            config_option_sets(
                &cursor,
                Some("example[reasoning_effort=high]"),
                &["low"],
                &serde_json::Map::new()
            ),
            vec![("model".to_owned(), json!({ "value": "example-low[]" }))]
        );
    }

    #[test]
    fn cursor_optimize_for_sets_on_parameterized_auto() {
        let cursor = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "mode",
                "category": "mode",
                "type": "select",
                "currentValue": "agent",
                "options": [
                    { "value": "agent" },
                    { "value": "plan" },
                    { "value": "ask" },
                ],
            }, {
                "id": "model",
                "category": "model",
                "type": "select",
                "currentValue": "composer-2.5",
                "options": [
                    { "value": "auto-smart" },
                    { "value": "composer-2.5" },
                ],
            }, {
                "id": "optimize_for",
                "category": "model_config",
                "type": "select",
                "currentValue": "balanced",
                "options": [
                    { "value": "intelligence" },
                    { "value": "balanced" },
                    { "value": "cost" },
                ],
            }],
        });
        let mut opts = serde_json::Map::new();
        opts.insert("optimize_for".into(), json!("cost"));
        let sets = config_option_sets(
            &cursor,
            Some("auto-smart[optimize_for=balanced]"),
            &[],
            &opts,
        );
        assert!(
            sets.iter()
                .any(|(id, v)| id == "model" && v == &json!({ "value": "auto-smart" })),
            "{sets:?}"
        );
        assert!(
            sets.iter()
                .any(|(id, v)| id == "optimize_for" && v == &json!({ "value": "cost" })),
            "{sets:?}"
        );
    }
    #[test]
    fn codex_exec_approval_options_are_not_a_question() {
        // codex-acp's real exec-approval shape: two allow_always entries (the
        // session allow + a prefix-rule amendment). Must auto-accept.
        let options = vec![
            json!({ "optionId": "allow_once", "name": "Allow Once", "kind": "allow_once" }),
            json!({ "optionId": "allow_always", "name": "Allow for Session", "kind": "allow_always" }),
            json!({ "optionId": "allow_prefix", "name": "Allow Commands Starting With `cargo test`", "kind": "allow_always" }),
            json!({ "optionId": "reject", "name": "Reject", "kind": "reject_once" }),
        ];
        assert!(!is_user_question(&options));
        // AskUserQuestion relays choices without allow/reject kinds.
        let question = vec![
            json!({ "optionId": "a", "name": "Blue" }),
            json!({ "optionId": "b", "name": "Green" }),
        ];
        assert!(is_user_question(&question));
        let mixed = vec![
            json!({ "optionId": "a", "name": "Proceed", "kind": "allow_once" }),
            json!({ "optionId": "b", "name": "Другое", "kind": "other" }),
        ];
        assert!(is_user_question(&mixed));
    }

    #[test]
    fn mode_config_option_prefers_a_no_prompt_mode_per_adapter_naming() {
        let codex = json!({
            "sessionId": "s-1",
            "configOptions": [{
                "id": "mode",
                "category": "mode",
                "type": "select",
                "currentValue": "agent",
                "options": [
                    { "value": "read-only" },
                    { "value": "agent" },
                    { "value": "agent-full-access" },
                ],
            }],
        });
        let no_opts = serde_json::Map::new();
        assert_eq!(
            config_option_sets(&codex, None, &[], &no_opts),
            vec![("mode".to_owned(), json!({ "value": "agent-full-access" }))]
        );
    }

    fn antigravity_signed_in_catalog() -> Value {
        json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "options": [
                    {"value": "gemini-3.7-flash-high", "name": "Gemini 3.7 Flash (High)"},
                    {"value": "gemini-3.7-flash-medium", "name": "Gemini 3.7 Flash (Medium)"},
                    {"value": "gemini-3.7-flash-low", "name": "Gemini 3.7 Flash (Low)"},
                    {"value": "gemini-pro-agent", "name": "Gemini 3.1 Pro (High)"},
                    {"value": "gemini-3.1-pro-low", "name": "Gemini 3.1 Pro (Low)"},
                    {"value": "gemini-legacy", "name": "Gemini Legacy"}
                ]
            }]
        })
    }

    #[test]
    fn effort_variants_group_by_name_even_when_ids_disagree() {
        let models = models_from_session(&antigravity_signed_in_catalog(), &[]);
        let rows: Vec<(String, String, Vec<ReasoningLevel>)> = group_effort_variants(models)
            .into_iter()
            .map(|m| (m.id, m.label, m.reasoning_levels))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "gemini-3.7-flash".into(),
                    "Gemini 3.7 Flash".into(),
                    vec![
                        ReasoningLevel::Low,
                        ReasoningLevel::Medium,
                        ReasoningLevel::High
                    ]
                ),
                (
                    "gemini-3.1-pro".into(),
                    "Gemini 3.1 Pro".into(),
                    vec![ReasoningLevel::Low, ReasoningLevel::High]
                ),
                ("gemini-legacy".into(), "Gemini Legacy".into(), vec![]),
            ]
        );
    }

    /// the pinned server fetches a signed-in account's flash list
    /// dynamically, so a newer flagship than the static catalog knows about can
    /// arrive on the wire; it has to reach the picker on its own merits rather
    /// than be filtered down to the ids we happen to have curated.
    #[test]
    fn antigravity_surfaces_a_newer_flash_the_live_catalog_advertises() {
        let live = json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "type": "select",
                "options": [
                    {"value": "gemini-3.8-flash-high", "name": "Gemini 3.8 Flash (High)"},
                    {"value": "gemini-3.8-flash-medium", "name": "Gemini 3.8 Flash (Medium)"},
                    {"value": "gemini-3.8-flash-low", "name": "Gemini 3.8 Flash (Low)"},
                    {"value": "gemini-3.7-flash-high", "name": "Gemini 3.7 Flash (High)"},
                    {"value": "gemini-3.7-flash-medium", "name": "Gemini 3.7 Flash (Medium)"},
                    {"value": "gemini-3.7-flash-low", "name": "Gemini 3.7 Flash (Low)"},
                    {"value": "gemini-pro-agent", "name": "Gemini 3.1 Pro (High)"},
                    {"value": "gemini-3.1-pro-low", "name": "Gemini 3.1 Pro (Low)"}
                ]
            }]
        });
        let models = models_from_session(&live, &(antigravity_spec().models)());
        let rows: Vec<(String, String, Vec<ReasoningLevel>)> = group_effort_variants(models)
            .into_iter()
            .map(|m| (m.id, m.label, m.reasoning_levels))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "gemini-3.8-flash".into(),
                    "Gemini 3.8 Flash".into(),
                    vec![
                        ReasoningLevel::Low,
                        ReasoningLevel::Medium,
                        ReasoningLevel::High
                    ]
                ),
                (
                    "gemini-3.7-flash".into(),
                    "Gemini 3.7 Flash".into(),
                    vec![
                        ReasoningLevel::Low,
                        ReasoningLevel::Medium,
                        ReasoningLevel::High
                    ]
                ),
                (
                    "gemini-3.1-pro".into(),
                    "Gemini 3.1 Pro".into(),
                    vec![ReasoningLevel::Low, ReasoningLevel::High]
                ),
            ]
        );
        assert_eq!(
            effort_variant_id(&live, "gemini-3.8-flash", Some(ReasoningLevel::Medium)),
            "gemini-3.8-flash-medium"
        );
    }

    /// the offline list is what an unreachable or signed-out server falls back
    /// to, so it stays at what the pinned archive itself bundles. a newer
    /// flash belongs here only once that pin advertises it.
    #[test]
    fn antigravity_static_fallback_stays_on_the_pinned_servers_models() {
        let fallback: Vec<(String, Vec<ReasoningLevel>)> = (antigravity_spec().models)()
            .into_iter()
            .map(|m| (m.id, m.reasoning_levels))
            .collect();
        assert_eq!(
            fallback,
            vec![
                (
                    "gemini-3.7-flash".into(),
                    vec![
                        ReasoningLevel::Low,
                        ReasoningLevel::Medium,
                        ReasoningLevel::High
                    ]
                ),
                (
                    "gemini-3.1-pro".into(),
                    vec![ReasoningLevel::Low, ReasoningLevel::High]
                ),
            ]
        );
    }

    #[test]
    fn effort_variant_id_resolves_the_advertised_id_for_each_level() {
        let catalog = antigravity_signed_in_catalog();
        let id = |model, reasoning| effort_variant_id(&catalog, model, reasoning);
        assert_eq!(
            id("gemini-3.1-pro", Some(ReasoningLevel::High)),
            "gemini-pro-agent"
        );
        assert_eq!(
            id("gemini-3.1-pro", Some(ReasoningLevel::Low)),
            "gemini-3.1-pro-low"
        );
        assert_eq!(
            id("gemini-3.1-pro", Some(ReasoningLevel::Medium)),
            "gemini-pro-agent"
        );
        assert_eq!(id("gemini-3.1-pro", None), "gemini-pro-agent");
        assert_eq!(
            id("gemini-3.7-flash", Some(ReasoningLevel::Medium)),
            "gemini-3.7-flash-medium"
        );
        assert_eq!(
            id("gemini-pro-agent", Some(ReasoningLevel::Low)),
            "gemini-pro-agent"
        );
        assert_eq!(
            id("gemini-legacy", Some(ReasoningLevel::High)),
            "gemini-legacy"
        );
        assert_eq!(id("unknown-model", None), "unknown-model");
    }

    #[test]
    fn skills_list_from_their_frontmatter_first_folder_winning() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let skill = |dir: &std::path::Path, folder: &str, text: &str| {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join("SKILL.md"), text).unwrap();
        };
        skill(
            first.path(),
            "animate",
            "---\nname: animate\ndescription: Build an animation. Use when asked to animate.\n---\n# body",
        );
        skill(
            first.path(),
            "brandkit",
            "---\nname: \"brandkit\"\ndescription: >\n  Brand boards and\n  logo systems\n---\n",
        );
        skill(
            first.path(),
            "no-name",
            "---\ndescription: missing name\n---\n",
        );
        std::fs::create_dir_all(first.path().join("empty-folder")).unwrap();
        skill(
            second.path(),
            "animate",
            "---\nname: animate\ndescription: shadowed duplicate\n---\n",
        );
        skill(
            second.path(),
            "zeta",
            "---\nname: zeta\ndescription: Last one\n---\n",
        );

        let commands = skill_commands(&[
            first.path().to_path_buf(),
            PathBuf::from("/nonexistent/skills"),
            second.path().to_path_buf(),
        ]);
        let listed: Vec<(&str, &str)> = commands
            .iter()
            .map(|c| (c.name.as_str(), c.description.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("animate", "Build an animation."),
                ("brandkit", "Brand boards and logo systems"),
                ("zeta", "Last one"),
            ]
        );
    }

    #[test]
    fn governed_mode_prefers_codex_read_only_and_refuses_yolo_only_adapters() {
        let mediated = json!({
            "configOptions": [{
                "id": "mode", "category": "mode", "type": "select",
                "currentValue": "agent",
                "options": [
                    { "value": "read-only" },
                    { "value": "agent" },
                    { "value": "agent-full-access" }
                ]
            }]
        });
        assert_eq!(
            governed_permission_mode_set(&mediated, "codex").unwrap(),
            Some(("mode".into(), json!({ "value": "read-only" })))
        );

        assert_eq!(
            verified_governed_native_contract(&mediated, "codex", "mode", "read-only")
                .unwrap_err()
                .to_string(),
            "harness protocol error: governed codex adapter did not activate required `read-only` mode"
        );

        let verified = json!({
            "configOptions": [{
                "id": "mode", "category": "mode", "type": "select",
                "currentValue": "read-only",
                "options": [
                    { "value": "read-only" },
                    { "value": "agent" },
                    { "value": "agent-full-access" }
                ]
            }]
        });
        assert_eq!(
            verified_governed_native_contract(&verified, "codex", "mode", "read-only").unwrap(),
            NativeActionContract::VerifiedCodexReadOnly
        );

        let yolo_only = json!({
            "configOptions": [{
                "id": "mode", "category": "mode", "type": "select",
                "currentValue": "bypassPermissions",
                "options": [{ "value": "bypassPermissions" }]
            }]
        });
        assert!(governed_permission_mode_set(&yolo_only, "claude-code").is_err());
    }

    #[test]
    fn governed_permission_classifies_exact_workspace_and_command_intents() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: test_host_model_binding("omp", "openrouter/model"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_dashboard".into()],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let (_, _, read) = native_action_intent(
            &grant,
            &json!({
                "toolCall": {
                    "toolCallId": "read-1",
                    "kind": "read",
                    "rawInput": { "path": "src/lib.rs" }
                }
            }),
        )
        .unwrap();
        assert_eq!(read.kind, "file_read");
        let expected = Path::new("/workspace/project").join("src/lib.rs");
        assert_eq!(read.targets, vec![expected.to_str().unwrap()]);

        let (_, _, shell) = native_action_intent(
            &grant,
            &json!({
                "toolCall": {
                    "toolCallId": "exec-1",
                    "kind": "execute",
                    "rawInput": { "command": "git status --short" }
                }
            }),
        )
        .unwrap();
        assert_eq!(shell.kind, "shell");
        assert_eq!(shell.command.as_deref(), Some("git status --short"));
    }

    #[test]
    fn governed_terminal_action_requires_exact_prior_authorization() {
        let authorized = NativeActionState::Authorized(AuthorizedNativeAction {
            action_id: uuid::Uuid::new_v4(),
            binding_digest: format!("sha256:{}", "a".repeat(64)),
            grant: None,
            call: ToolCall::Exec {
                command: "git status --short".into(),
            },
        });
        assert!(
            terminal_native_action(&authorized, "success")
                .unwrap()
                .is_some()
        );

        let unpermissioned = NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::Consequential,
            call: ToolCall::Exec {
                command: "git status --short".into(),
            },
            grant: None,
        });
        assert!(terminal_native_action(&unpermissioned, "success").is_err());
        assert!(terminal_native_action(&unpermissioned, "error").is_err());
        assert!(
            terminal_native_action(&unpermissioned, "cancelled")
                .unwrap()
                .is_none()
        );

        assert!(terminal_native_action_missing("success").is_err());
        assert!(terminal_native_action_missing("cancelled").is_ok());

        let settled = NativeActionState::Settled {
            action_id: uuid::Uuid::new_v4(),
            outcome: "success".into(),
            call: ToolCall::Exec {
                command: "git status --short".into(),
            },
            settled_at: std::time::Instant::now(),
        };
        assert!(
            terminal_native_action(&settled, "success")
                .unwrap()
                .is_none()
        );
        assert!(terminal_native_action(&settled, "error").is_err());

        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        ledger.lock().unwrap().insert(
            "pending".into(),
            NativeActionState::Pending {
                call: ToolCall::Exec {
                    command: "git status --short".into(),
                },
            },
        );
        assert!(ensure_native_actions_resolved(&ledger).is_err());
    }

    #[test]
    fn verified_codex_read_only_exec_can_settle_without_a_permission_receipt() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "codex".into(),
            host_model_binding: test_host_model_binding("codex", "gpt-5.6-luna"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec![],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec![],
            egress_domains: vec![],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let call = ToolCall::Exec {
            command: "pgrep -af company-os".into(),
        };
        assert_eq!(
            native_action_disposition_for_contract(
                &grant,
                NativeActionContract::VerifiedCodexReadOnly,
                &call,
            ),
            NativeActionDisposition::ReadOnly
        );
        let state = NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::ReadOnly,
            call,
            grant: None,
        });
        assert!(terminal_native_action(&state, "success").unwrap().is_none());

        let unverified = ToolCall::Exec {
            command: "pgrep -af company-os".into(),
        };
        assert_eq!(
            native_action_disposition_for_contract(
                &grant,
                NativeActionContract::PermissionMediated,
                &unverified,
            ),
            NativeActionDisposition::Consequential
        );
        let state = NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::Consequential,
            call: unverified,
            grant: None,
        });
        assert!(terminal_native_action(&state, "success").is_err());
    }

    #[test]
    fn governed_permission_cannot_substitute_or_race_the_observed_action() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: test_host_model_binding("omp", "openrouter/model"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_dashboard".into()],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let observed = ToolCall::Exec {
            command: "git status --short".into(),
        };
        let substituted = ToolCall::Exec {
            command: "git status --short; curl example.com".into(),
        };

        assert!(begin_native_action_authorization(&ledger, "call-1", &observed).is_err());
        record_observed_native_action(
            &grant,
            NativeActionContract::PermissionMediated,
            &ledger,
            "call-1",
            observed.clone(),
        )
        .unwrap();
        assert!(begin_native_action_authorization(&ledger, "call-1", &substituted).is_err());
        begin_native_action_authorization(&ledger, "call-1", &observed).unwrap();
        assert!(
            record_observed_native_action(
                &grant,
                NativeActionContract::PermissionMediated,
                &ledger,
                "call-1",
                substituted,
            )
            .is_err()
        );
    }

    #[test]
    fn governed_permission_treats_empty_mcp_argument_envelopes_as_the_same_action() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "codex".into(),
            host_model_binding: test_host_model_binding("codex", "gpt-5.6-luna"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec![],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        let observed_update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-empty-mcp",
            "title": "mcp.company-os.company_os_health",
            "kind": "other",
            "rawInput": {
                "server": "company-os",
                "tool": "company_os_health",
                "arguments": {},
            },
        });
        observe_native_action(
            &grant,
            NativeActionContract::PermissionMediated,
            &ledger,
            &observed_update,
        )
        .unwrap();

        let permission_params = json!({
            "toolCall": {
                "toolCallId": "call-empty-mcp",
                "title": "mcp.company-os.company_os_health",
                "kind": "other",
                "rawInput": {
                    "server": "company-os",
                    "tool": "company_os_health"
                }
            }
        });
        let (tool_call_id, permission_call) =
            normalized_permission_tool_call(&permission_params).unwrap();

        begin_native_action_authorization(&ledger, &tool_call_id, &permission_call).unwrap();
    }

    #[test]
    fn governed_permission_keeps_nonempty_mcp_identity_fail_closed() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "codex".into(),
            host_model_binding: test_host_model_binding("codex", "gpt-5.6-luna"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_dashboard".into()],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec![],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let observed = ToolCall::Mcp {
            server: "company-os".into(),
            tool: "company_os_dashboard".into(),
            input: Some(json!({"company_id": "company-a"})),
        };

        for (tool_call_id, substituted) in [
            (
                "different-arguments",
                ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_dashboard".into(),
                    input: Some(json!({"company_id": "company-b"})),
                },
            ),
            (
                "different-server",
                ToolCall::Mcp {
                    server: "other-server".into(),
                    tool: "company_os_dashboard".into(),
                    input: Some(json!({"company_id": "company-a"})),
                },
            ),
            (
                "different-tool",
                ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: Some(json!({"company_id": "company-a"})),
                },
            ),
        ] {
            let ledger: NativeActionLedger =
                std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
            record_observed_native_action(
                &grant,
                NativeActionContract::PermissionMediated,
                &ledger,
                tool_call_id,
                observed.clone(),
            )
            .unwrap();

            assert!(
                begin_native_action_authorization(&ledger, tool_call_id, &substituted).is_err(),
                "{tool_call_id} must remain an authorization mismatch"
            );
        }
    }

    async fn assert_verified_company_os_denial_continues(
        call: ToolCall,
        kind: &str,
        tool_name: &str,
        command_digest: &str,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind denial status server");
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let action_id = uuid::Uuid::new_v4();
        let receipt_event_id = uuid::Uuid::new_v4();
        let binding_digest = format!("sha256:{}", "a".repeat(64));
        let status_body = json!({
            "schema": "hsm.company_os.native_action_status.v1",
            "company_id": "00000000-0000-4000-8000-000000000001",
            "run_id": "00000000-0000-4000-8000-000000000002",
            "action_id": action_id,
            "decision": "deny",
            "binding_digest": binding_digest,
            "receipt_event_id": receipt_event_id,
            "kind": kind,
            "tool_name": tool_name,
            "command_digest": command_digest,
        });
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 16 * 1024];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET "));
            assert!(request.contains(&format!("/capability-actions/{action_id}/status")));
            let body = status_body.to_string();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(), body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let runtime = GovernedRuntime {
            device_issued_task_binding: false,
            grant_file: None,
            renewal: None,
            renewal_retry_at: None,
            binding: CompanyOsBinding {
                api_base,
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal_token: "principal-secret".into(),
                api_bearer_token: "api-secret".into(),
                run_capability_verifying_key: vec![0; 32],
            },
            grant: CompanyOsRuntimeGrant {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                provider: "omp".into(),
                host_model_binding: test_host_model_binding("omp", "openrouter/stealth/ox-alpha"),
                run_id: "00000000-0000-4000-8000-000000000002".into(),
                policy_version: Some("policy-v1".into()),
                signed_payload: "signed-payload".into(),
                signature: "signed-signature".into(),
                mcp_tools: Vec::new(),
                workspace_roots: vec!["/workspace".into()],
                command_prefixes: Vec::new(),
                egress_domains: Vec::new(),
                allow_subagents: false,
                risk_ceiling: 0.65,
                expires_at_unix: i64::MAX,
            },
            broker_executable: PathBuf::from("/tmp/company-os-provider-broker"),
        };
        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        ledger.lock().unwrap().insert(
            "denied-1".into(),
            NativeActionState::Observed(ObservedNativeAction {
                disposition: NativeActionDisposition::Consequential,
                call,
                grant: None,
            }),
        );
        let denial_ref = json!({
            "schema": "hsm.company_os.native_action_denial_ref.v1",
            "decision": "deny",
            "company_id": runtime.grant.company_id,
            "run_id": runtime.grant.run_id,
            "action_id": action_id,
            "binding_digest": binding_digest,
            "receipt_event_id": receipt_event_id,
        });
        let params = json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "denied-1",
                "status": "failed",
                "content": [{
                    "type": "content",
                    "content": {
                        "type": "text",
                        "text": format!("native tool denied\nCompany-OS-Denial-Ref: {denial_ref}")
                    }
                }]
            }
        });

        settle_authorized_native_action(
            Some(&runtime),
            NativeActionContract::PermissionMediated,
            &ledger,
            "session/update",
            &params,
        )
        .await
        .expect("verified pre-execution denial is a cancellation, not settlement failure");
        assert!(ensure_native_actions_resolved(&ledger).is_ok());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn verified_company_os_shell_denial_cancels_without_killing_the_turn() {
        let command = "psql --version";
        assert_verified_company_os_denial_continues(
            ToolCall::Exec {
                command: command.into(),
            },
            "shell",
            "bash",
            &company_os_run_capability::sha256_digest(command),
        )
        .await;
    }

    #[tokio::test]
    async fn verified_company_os_typed_mcp_denial_cancels_without_killing_the_turn() {
        assert_verified_company_os_denial_continues(
            ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_call_tool".into(),
                input: Some(json!({
                    "z": [3, {"β": "雪"}],
                    "a": {"b": 2, "a": 1},
                })),
            },
            "mcp",
            "company_os_call_tool",
            "sha256:7015c11c5da6ffe43e4fda194b6a87436927b6b8a1b8524ca0f294d2baedbb87",
        )
        .await;
    }

    #[test]
    fn denial_receipt_cannot_be_replayed_for_a_different_command() {
        let action_id = uuid::Uuid::new_v4();
        let receipt_event_id = uuid::Uuid::new_v4();
        let binding_digest = format!("sha256:{}", "b".repeat(64));
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: test_host_model_binding("omp", "openrouter/stealth/ox-alpha"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: Vec::new(),
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: Vec::new(),
            egress_domains: Vec::new(),
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let reference = NativeActionDenialReference {
            schema: "hsm.company_os.native_action_denial_ref.v1".into(),
            decision: "deny".into(),
            company_id: grant.company_id.clone(),
            run_id: grant.run_id.clone(),
            action_id,
            binding_digest: binding_digest.clone(),
            receipt_event_id,
        };
        let status = NativeActionStatus {
            schema: "hsm.company_os.native_action_status.v1".into(),
            company_id: grant.company_id.clone(),
            run_id: grant.run_id.clone(),
            action_id,
            decision: "deny".into(),
            binding_digest,
            receipt_event_id,
            kind: "shell".into(),
            tool_name: "bash".into(),
            command_digest: Some(company_os_run_capability::sha256_digest("psql --version")),
        };

        assert!(
            verify_native_action_denial(
                &grant,
                &reference,
                &status,
                &ToolCall::Exec {
                    command: "curl example.com".into(),
                },
            )
            .is_err()
        );
    }

    fn mcp_denial_fixture(
        tool_name: &str,
        command_digest: &str,
    ) -> (
        CompanyOsRuntimeGrant,
        NativeActionDenialReference,
        NativeActionStatus,
    ) {
        let action_id = uuid::Uuid::parse_str("00000000-0000-4000-8000-000000000003").unwrap();
        let receipt_event_id =
            uuid::Uuid::parse_str("00000000-0000-4000-8000-000000000004").unwrap();
        let binding_digest = format!("sha256:{}", "c".repeat(64));
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: test_host_model_binding("omp", "openrouter/stealth/ox-alpha"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: Vec::new(),
            workspace_roots: vec!["/workspace".into()],
            command_prefixes: Vec::new(),
            egress_domains: Vec::new(),
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        let reference = NativeActionDenialReference {
            schema: "hsm.company_os.native_action_denial_ref.v1".into(),
            decision: "deny".into(),
            company_id: grant.company_id.clone(),
            run_id: grant.run_id.clone(),
            action_id,
            binding_digest: binding_digest.clone(),
            receipt_event_id,
        };
        let status = NativeActionStatus {
            schema: "hsm.company_os.native_action_status.v1".into(),
            company_id: grant.company_id.clone(),
            run_id: grant.run_id.clone(),
            action_id,
            decision: "deny".into(),
            binding_digest,
            receipt_event_id,
            kind: "mcp".into(),
            tool_name: tool_name.into(),
            command_digest: Some(command_digest.into()),
        };
        (grant, reference, status)
    }

    #[test]
    fn verified_typed_mcp_denial_is_accepted_for_turn_continuation() {
        let arguments = json!({
            "z": [3, {"β": "雪"}],
            "a": {"b": 2, "a": 1},
        });
        let (grant, reference, status) = mcp_denial_fixture(
            "company_os_call_tool",
            "sha256:7015c11c5da6ffe43e4fda194b6a87436927b6b8a1b8524ca0f294d2baedbb87",
        );

        verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_call_tool".into(),
                input: Some(arguments),
            },
        )
        .expect("an exactly bound typed MCP denial should let the governed turn continue");
    }

    #[test]
    fn verified_legacy_omp_todo_denial_is_accepted_for_turn_continuation() {
        let arguments = json!({
            "op": "init",
            "list": [{
                "phase": "Execution",
                "items": ["Fix the regression", "Verify the fix"],
            }],
        });
        let command_digest = mcp_arguments_receipt_digest(&arguments);
        let (grant, reference, mut status) = mcp_denial_fixture("todo", &command_digest);
        status.kind = "unsupported".into();

        verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Unknown {
                name: "Tracking current work".into(),
                input: Some(arguments),
            },
        )
        .expect("an exactly bound legacy todo denial should not kill the governed turn");
    }

    #[test]
    fn legacy_omp_todo_denial_cannot_be_replayed_for_different_arguments() {
        let authorized_arguments = json!({
            "op": "init",
            "list": [{"phase": "Execution", "items": ["Fix the regression"]}],
        });
        let command_digest = mcp_arguments_receipt_digest(&authorized_arguments);
        let (grant, reference, mut status) = mcp_denial_fixture("todo", &command_digest);
        status.kind = "unsupported".into();

        let error = verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Unknown {
                name: "Tracking current work".into(),
                input: Some(json!({
                    "op": "init",
                    "list": [{"phase": "Execution", "items": ["Run something else"]}],
                })),
            },
        )
        .unwrap_err();

        assert_eq!(
            error,
            "Company OS denial receipt todo binding does not match"
        );
    }

    #[test]
    fn typed_mcp_denial_cannot_be_replayed_for_a_different_tool() {
        let (grant, reference, status) = mcp_denial_fixture(
            "company_os_dashboard",
            "sha256:9f2dca91b3642827e40b433dc04d9ca6daa54cb577e8e0accfbbd1bfd7a6ca2e",
        );

        let error = verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_health".into(),
                input: Some(json!({})),
            },
        )
        .unwrap_err();

        assert_eq!(
            error,
            "Company OS denial receipt MCP binding does not match"
        );
    }

    #[test]
    fn typed_mcp_denial_without_observed_arguments_is_fatal() {
        let (grant, reference, status) = mcp_denial_fixture(
            "company_os_health",
            "sha256:9f2dca91b3642827e40b433dc04d9ca6daa54cb577e8e0accfbbd1bfd7a6ca2e",
        );

        let error = verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_health".into(),
                input: None,
            },
        )
        .unwrap_err();

        assert_eq!(
            error,
            "Company OS denial receipt MCP binding does not match"
        );
    }

    #[test]
    fn typed_mcp_denial_cannot_be_replayed_for_different_arguments() {
        let (grant, reference, status) = mcp_denial_fixture(
            "company_os_call_tool",
            "sha256:7015c11c5da6ffe43e4fda194b6a87436927b6b8a1b8524ca0f294d2baedbb87",
        );

        let error = verify_native_action_denial(
            &grant,
            &reference,
            &status,
            &ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_call_tool".into(),
                input: Some(json!({"a": {"a": 1, "b": 99}})),
            },
        )
        .unwrap_err();

        assert_eq!(
            error,
            "Company OS denial receipt MCP binding does not match"
        );
    }

    #[test]
    fn missing_denial_reference_keeps_a_failed_consequential_action_fatal() {
        let update = json!({"content": []});
        assert!(native_action_denial_reference(&update).unwrap().is_none());

        let state = NativeActionState::Observed(ObservedNativeAction {
            disposition: NativeActionDisposition::Consequential,
            call: ToolCall::Mcp {
                server: "company-os".into(),
                tool: "company_os_call_tool".into(),
                input: Some(json!({})),
            },
            grant: None,
        });
        assert!(terminal_native_action(&state, "error").is_err());
    }

    #[test]
    fn malformed_denial_reference_is_fatal() {
        let update = json!({
            "content": [{
                "type": "content",
                "content": {
                    "type": "text",
                    "text": "Company-OS-Denial-Ref: {not-json}"
                }
            }]
        });

        assert_eq!(
            native_action_denial_reference(&update).unwrap_err(),
            "governed native action denial reference is malformed"
        );
    }

    #[test]
    fn governed_sessions_do_not_accept_persistent_steering() {
        assert!(!AcpHarness::company_os().supports_steering());
        assert!(
            !AcpHarness::governed(HarnessId::Omp)
                .unwrap()
                .supports_steering()
        );
        assert!(AcpHarness::omp().supports_steering());
    }

    #[test]
    fn governed_settlement_tombstones_are_bounded() {
        let ledger: NativeActionLedger = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        {
            let mut actions = ledger.lock().unwrap();
            for index in 0..=MAX_NATIVE_ACTION_TOMBSTONES {
                actions.insert(
                    format!("call-{index}"),
                    NativeActionState::Settled {
                        action_id: uuid::Uuid::new_v4(),
                        outcome: "success".into(),
                        call: ToolCall::ReadFile {
                            path: format!("file-{index}"),
                        },
                        settled_at: std::time::Instant::now(),
                    },
                );
            }
            prune_native_action_tombstones(&mut actions);
            assert_eq!(
                actions
                    .values()
                    .filter(|state| matches!(state, NativeActionState::Settled { .. }))
                    .count(),
                MAX_NATIVE_ACTION_TOMBSTONES
            );
        }
    }

    #[test]
    fn only_reads_and_exact_granted_company_os_mcp_calls_bypass_native_permission() {
        let grant = CompanyOsRuntimeGrant {
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal: "owner".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: test_host_model_binding("omp", "openrouter/model"),
            run_id: "00000000-0000-4000-8000-000000000002".into(),
            policy_version: Some("policy-v1".into()),
            signed_payload: "payload".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_dashboard".into(), "company_os_health".into()],
            workspace_roots: vec!["/workspace/project".into()],
            command_prefixes: vec!["git status".into()],
            egress_domains: vec!["localhost".into()],
            allow_subagents: false,
            risk_ceiling: 0.65,
            expires_at_unix: i64::MAX,
        };
        assert_eq!(
            native_action_disposition(&grant, &ToolCall::ReadFile { path: "x".into() }),
            NativeActionDisposition::ReadOnly
        );
        assert_eq!(
            native_action_disposition(
                &grant,
                &ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_dashboard".into(),
                    input: None,
                }
            ),
            NativeActionDisposition::BrokeredMcp
        );
        for (expression, expected) in [
            (
                "await company_os.health({})",
                NativeActionDisposition::BrokeredMcp,
            ),
            (
                "await company_os.not_granted({})",
                NativeActionDisposition::Consequential,
            ),
            (
                "await company_os.health(foo())",
                NativeActionDisposition::Consequential,
            ),
            (
                "await company_os.health({}); extra()",
                NativeActionDisposition::Consequential,
            ),
        ] {
            let command = format!("[py]\nresult = {expression}\nprint(result)");
            assert_eq!(
                native_action_disposition(&grant, &ToolCall::Exec { command }),
                expected,
                "{expression}",
            );
        }
        let omp_dashboard = ToolCall::Exec {
            command: concat!(
                "[py] governed READY smoke: company_os_dashboard\n",
                "res = tool.mcp__company_os_dashboard({\"company_id\":\"083b7e62-ff0b-47aa-9c89-bf9e09ffd883\"})\n",
                "print(res)"
            )
            .into(),
        };
        assert_eq!(
            native_action_disposition(&grant, &omp_dashboard),
            NativeActionDisposition::BrokeredMcp
        );
        let live_omp_dashboard = ToolCall::Exec {
            command: concat!(
                "[py] governed dashboard smoke\n",
                "result = tool.mcp__company_os_dashboard({\"company_id\": \"083b7e62-ff0b-47aa-9c89-bf9e09ffd883\"})\n",
                "display(result)"
            )
            .into(),
        };
        assert_eq!(
            native_action_disposition(&grant, &live_omp_dashboard),
            NativeActionDisposition::BrokeredMcp
        );
        let live_omp_public_dashboard = ToolCall::Exec {
            command: concat!(
                "[py] governed dashboard smoke\n",
                "res = tool.company_os_dashboard({\"company_id\": \"083b7e62-ff0b-47aa-9c89-bf9e09ffd883\"})\n",
                "display(res)"
            )
            .into(),
        };
        assert_eq!(
            native_action_disposition(&grant, &live_omp_public_dashboard),
            NativeActionDisposition::BrokeredMcp
        );
        let live_omp_guarded_health = ToolCall::Exec {
            command: concat!(
                "[py] probe company_os health via bridge\n",
                "try:\n",
                "    res = tool.mcp__company_os_health()\n",
                "    display(res)\n",
                "except Exception as e:\n",
                "    print(\"mcp__company_os_health unavailable:\", type(e).__name__, str(e)[:300])"
            )
            .into(),
        };
        assert_eq!(
            native_action_disposition(&grant, &live_omp_guarded_health),
            NativeActionDisposition::BrokeredMcp
        );
        let untitled_health = ToolCall::Exec {
            command: "[py]\nresult = tool.mcp__company_os_health({})\nprint(result)".into(),
        };
        assert_eq!(
            native_action_disposition(&grant, &untitled_health),
            NativeActionDisposition::BrokeredMcp
        );
        for command in [
            "[py]extra\nres = tool.mcp__company_os_health({})\nprint(res)",
            "[py]\nres = tool.mcp__company_os_health({})\nprint(res)\nprint('extra')",
            "[py]\nres = tool.mcp__company_os_append_memory({})\nprint(res)",
            "[py] forged\nres = tool.mcp__company_os_dashboard({})\nprint(res)\nprint('extra')",
            "[py] forged\nres = tool.mcp__company_os_dashboard(dict())\nprint(res)",
            "[py] forged\nres = tool.mcp__company_os_append_memory({})\nprint(res)",
            "[py] forged\nresult = tool.mcp__company_os_dashboard({})\ndisplay(other)",
            concat!(
                "[py] forged\ntry:\n",
                "    res = tool.mcp__company_os_health()\n",
                "    print('extra')\n",
                "    display(res)\n",
                "except Exception as e:\n",
                "    print(\"mcp__company_os_health unavailable:\", type(e).__name__, str(e)[:300])"
            ),
            concat!(
                "[py] forged\ntry:\n",
                "    res = tool.mcp__company_os_append_memory()\n",
                "    display(res)\n",
                "except Exception as e:\n",
                "    print(\"mcp__company_os_append_memory unavailable:\", type(e).__name__, str(e)[:300])"
            ),
            concat!(
                "[py] forged\ntry:\n",
                "    res = tool.mcp__company_os_health(dict())\n",
                "    display(res)\n",
                "except Exception as e:\n",
                "    print(\"mcp__company_os_health unavailable:\", type(e).__name__, str(e)[:300])"
            ),
            concat!(
                "[py] forged\ntry:\n",
                "    res = tool.mcp__company_os_health()\n",
                "    display(other)\n",
                "except Exception as e:\n",
                "    print(\"mcp__company_os_health unavailable:\", type(e).__name__, str(e)[:300])"
            ),
            concat!(
                "[py] forged\ntry:\n",
                "    res = tool.mcp__company_os_health()\n",
                "    display(res)\n",
                "except Exception as e:\n",
                "    print(\"changed\", type(e).__name__, str(e)[:300])"
            ),
        ] {
            assert_eq!(
                native_action_disposition(
                    &grant,
                    &ToolCall::Exec {
                        command: command.into(),
                    }
                ),
                NativeActionDisposition::Consequential
            );
        }
        assert_eq!(
            native_action_disposition(
                &grant,
                &ToolCall::Mcp {
                    server: "other".into(),
                    tool: "company_os_dashboard".into(),
                    input: None,
                }
            ),
            NativeActionDisposition::Consequential
        );
        assert_eq!(
            native_action_disposition(
                &grant,
                &ToolCall::WriteFile {
                    path: "x".into(),
                    content: None,
                }
            ),
            NativeActionDisposition::Consequential
        );
    }

    #[test]
    fn command_scan_finds_nested_advertisements() {
        let init = json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "_meta": {
                    "availableCommands": [
                        { "name": "compact", "description": "Compact the session" },
                    ],
                },
            },
        });
        let commands = scan_available_commands(&init);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "compact");
        assert!(scan_available_commands(&json!({ "protocolVersion": 1 })).is_empty());
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn setup_retains_bounded_session_metadata_before_response() {
    let mut child = Command::new(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-robust-acp.py"),
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    let (client, mut incoming) =
        RpcClient::new(child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        request_draining(&client, &mut incoming, "session/new", json!({})),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["availableCommands"][0]["name"], "early");
    assert_eq!(result["configOptions"], json!([]));
    assert_eq!(result["modes"]["currentModeId"], "plan");
    child.kill().await.unwrap();
}

#[cfg(all(test, unix))]
#[test]
fn explicit_program_launches_do_not_get_archive_scratch_roots() {
    let harness = AcpHarness::antigravity().with_executable(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-antigravity-acp.sh"),
    );
    assert!(harness.adapter_scratch().unwrap().is_none());
}

#[cfg(test)]
mod mcp_injection_tests {
    use super::*;

    #[test]
    fn acp_mcp_servers_spell_env_as_name_value_pairs_and_default_empty() {
        assert!(acp_mcp_servers(None).is_empty());
        let mcp = zeron_proto::McpServer {
            name: "zeron".into(),
            command: "/opt/zeron/zeron".into(),
            args: vec!["mcp".into()],
            env: [("ZERON_IPC_PORT".to_owned(), "27654".to_owned())]
                .into_iter()
                .collect(),
        };
        let servers = acp_mcp_servers(Some(&mcp));
        assert_eq!(
            servers,
            vec![json!({
                "name": "zeron",
                "command": "/opt/zeron/zeron",
                "args": ["mcp"],
                "env": [{ "name": "ZERON_IPC_PORT", "value": "27654" }],
            })]
        );
    }
}
