//! ACP harness: spawns an Agent Client Protocol agent (JSON-RPC 2.0 over
//! stdio, protocol v1) and maps its session updates onto [`AgentEvent`]s. One
//! implementation covers every ACP agent; [`AcpHarness::grok`] configures it
//! for xAI's Grok Build (`grok agent stdio`), the first registered agent —
//! [`AcpHarness::hermes`] (Nous Research, `hermes acp`), [`AcpHarness::pi`]
//! (pi.dev via `pi-acp`), [`AcpHarness::omp`] (Oh My Pi, `omp acp`) and
//! [`AcpHarness::cursor`] (`cursor-agent acp`) followed.
//!
//! - `initialize` (protocolVersion 1, fs/terminal capabilities declined) →
//!   `session/new`, or `session/load` with a fresh-session fallback when
//!   resuming; replayed history during a load is dropped (the doc already
//!   holds it).
//! - `session/prompt` owns the turn: its response's `stopReason` ends the
//!   turn (`cancelled` → Interrupted, `refusal` → Errored, else Completed).
//! - `session/update` notifications normalize per [`normalize::map_update`]:
//!   message/thought chunks, tool calls with capped inline output + diffs,
//!   plans → Todo, `available_commands_update` → [`AgentEvent::AvailableCommands`].
//! - Permission requests are auto-accepted with the agent's preferred allow
//!   option — parity with the claude/codex harnesses' unattended yolo mode.
//! - Cursor's `cursor/*` extension methods get answered rather than refused:
//!   `ask_question` and `create_plan` BLOCK the turn until the client replies,
//!   so an unanswered one wedges the run. `ask_question` routes to the input
//!   bridge, `create_plan` auto-accepts, and todos render as a chip.
//! - Steering: agents advertising the `_session/steering` extension
//!   (`initialize._meta.steering.supported`) get mid-turn injection; others
//!   (Grok today) queue steers and deliver them as the next `session/prompt`
//!   at the turn boundary. The session stays parked between turns while the
//!   steering mailbox lives, like the codex harness.
//! - Interrupt: `session/cancel`, escalating SIGTERM → SIGKILL; the stream
//!   always ends with `Done { status: Interrupted }`.

mod cursor;
mod desktop_control;
mod normalize;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use company_os_viewport::{events_from_acp_update, sanitize_agent_events};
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
use crate::{
    Harness, HarnessError, HarnessExecutionLane, RunControls, Signal, send_signal, shutdown_child,
};
use normalize::{cursor_todo_events, map_update, parse_commands, preferred_allow_option};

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
    /// `npx -y <package>` fallback when the binary isn't installed — pinned
    /// so a cold launch is reproducible (npx caches after the first run).
    npx_package: Option<&'static str>,
    /// Extra install locations to probe after PATH.
    extra_paths: fn() -> Vec<PathBuf>,
    /// The agent's own CLI binary (`claude`, `codex`, …) — what "installed"
    /// means to the user. Distinct from `executable` where the spawned adapter
    /// wraps the CLI (`claude-agent-acp`, `codex-acp`, `pi-acp`), and the npx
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
    /// wire can't advertise because they aren't `thought_level` values
    /// (Claude's Ultrathink rides prompts via `prompt_transform`).
    ladder_extras: &'static [ReasoningLevel],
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
            "Company OS tool-name bridge for Oh My Pi: every governed server tool named `company_os_<suffix>` is exposed in this session as `mcp__company_os_<suffix>`. In particular, `company_os_health` -> `mcp__company_os_health`. Invoke the exposed `mcp__company_os_*` tool when the operator names its canonical `company_os_*` form; do not report the canonical name missing solely because OMP namespaces it.\n\n{prompt}"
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
        npx_package: None,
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
    }
}

/// PATH + login-shell + extra dirs + node-version-manager scan for a binary.
fn find_on_paths(exe: &str, extra: Vec<PathBuf>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join(exe))
                .collect()
        })
        .unwrap_or_default();
    if let Some(shell_path) = crate::shell_env::login_shell_path() {
        candidates.extend(
            std::env::split_paths(shell_path)
                .filter(|d| !d.as_os_str().is_empty())
                .map(|d| d.join(exe)),
        );
    }
    candidates.extend(extra);
    candidates.extend(
        crate::node_version_manager_bins()
            .into_iter()
            .map(|d| d.join(exe)),
    );
    candidates.into_iter().find(|p| p.exists())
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
        npx_package: Some("@agentclientprotocol/claude-agent-acp@0.66.0"),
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
    }
}

fn codex_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Codex,
        display_name: "Codex",
        executable: "codex-acp",
        env_override: "CODEX_ACP_EXECUTABLE",
        args: &[],
        npx_package: Some("@agentclientprotocol/codex-acp@1.1.14"),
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

fn grok_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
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
        args: &["agent", "stdio"],
        npx_package: Some("@xai-official/grok@1.0.0"),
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
        // No `_session/steering` extension: steers deliver at turn boundaries.
        steering_mode: SteeringMode::TurnBoundary,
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
        npx_package: None,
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
    }
}

fn hermes_install_paths() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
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
        npx_package: None,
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
    }
}

fn pi_spec() -> AcpAgentSpec {
    AcpAgentSpec {
        id: HarnessId::Pi,
        display_name: "Pi",
        executable: "pi-acp",
        env_override: "PI_ACP_EXECUTABLE",
        args: &[],
        npx_package: Some("pi-acp@0.0.33"),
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
        npx_package: None,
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
        npx_package: None,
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
    }
}

fn governed_catalog(harness: HarnessId, discovered: Vec<Model>) -> Vec<Model> {
    let harness = match harness {
        HarnessId::OpenRouter => crate::governed_catalog::GovernedHarness::OpenRouter,
        HarnessId::Pi => crate::governed_catalog::GovernedHarness::Pi,
        HarnessId::Omp => crate::governed_catalog::GovernedHarness::Omp,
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

/// The ACP harness. Construct with [`AcpHarness::grok`]; tests point it at a
/// fake agent with [`AcpHarness::with_executable`].
pub struct AcpHarness {
    spec: AcpAgentSpec,
    /// `Some` means the selected provider is only allowed to launch through
    /// the Company OS broker. `None` preserves the explicit local/dev ACP
    /// constructors (and the dedicated Company OS harness).
    governed_provider: Option<HarnessId>,
    executable: Option<PathBuf>,
    /// Grace between `session/cancel` and SIGTERM.
    interrupt_grace: Duration,
    /// Grace between SIGTERM and SIGKILL.
    kill_grace: Duration,
    /// Discovery result cache: the advertised commands survive across calls.
    commands: tokio::sync::OnceCell<Vec<SlashCommand>>,
    /// Model discovery cache: only a successful, non-empty probe is cached,
    /// so a mis-authed agent retries on the next picker open.
    models_cache: tokio::sync::OnceCell<Vec<Model>>,
}

/// The only environment contract a provider broker receives. The values are
/// all non-secret, server-owned grant metadata; provider credentials, bearer
/// tokens, and the ACP authority handoff are intentionally absent.
fn broker_environment(
    grant: &CompanyOsRuntimeGrant,
    run_capability_verifying_key: &[u8],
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
    grant: CompanyOsRuntimeGrant,
    /// Absolute path to the same broker that launched the admitted provider.
    /// Standard ACP adapters use it for the run-scoped Company OS MCP sidecar.
    broker_executable: PathBuf,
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
    let env = broker_environment(
        &runtime.grant,
        &runtime.binding.run_capability_verifying_key,
    )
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
            interrupt_grace: Duration::from_secs(2),
            kill_grace: Duration::from_secs(3),
            commands: tokio::sync::OnceCell::new(),
            models_cache: tokio::sync::OnceCell::new(),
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

    /// Grok Build (`grok agent stdio`) — xAI's native ACP agent.
    pub fn grok() -> Self {
        Self::with_spec(grok_spec())
    }

    /// Hermes Agent (`hermes acp`) — Nous Research's native ACP server.
    pub fn hermes() -> Self {
        Self::with_spec(hermes_spec())
    }

    /// The pi coding agent over ACP — the community `pi-acp` adapter wrapping
    /// pi's RPC mode.
    pub fn pi() -> Self {
        Self::with_spec(pi_spec())
    }

    /// Oh My Pi (`omp acp`) through its first-party native ACP server.
    pub fn omp() -> Self {
        Self::with_spec(omp_spec())
    }

    /// Use a fixed agent binary instead of PATH/known-location resolution.
    pub fn with_executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = Some(path.into());
        self
    }

    /// Tune the interrupt→SIGTERM→SIGKILL escalation timing.
    pub fn with_graces(mut self, interrupt_grace: Duration, kill_grace: Duration) -> Self {
        self.interrupt_grace = interrupt_grace;
        self.kill_grace = kill_grace;
        self
    }

    /// Test seam: the program `run` would spawn (the adapter binary, or npx
    /// for the pinned-package fallback).
    #[doc(hidden)]
    pub fn launch_program(&self) -> Result<PathBuf, HarnessError> {
        self.resolve_launch().map(|(program, _)| program)
    }

    /// Test seam exposing the complete launch contract. Governed providers
    /// return the Company OS broker plus its provider/protocol arguments;
    /// direct constructors return their native ACP command.
    #[doc(hidden)]
    pub fn launch_command(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
        self.resolve_launch()
    }

    /// Resolve what to spawn: the adapter binary itself, or `npx -y <pinned>`
    /// when the binary isn't installed but npx is. Returns the program plus
    /// the full argument list (npx package prefix + the spec's ACP args).
    fn resolve_launch(&self) -> Result<(PathBuf, Vec<String>), HarnessError> {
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
            return Ok((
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
            return Ok((p.clone(), spec_args));
        }
        if let Some(p) = std::env::var_os(self.spec.env_override)
            && !p.is_empty()
        {
            return Ok((PathBuf::from(p), spec_args));
        }
        if let Some(found) = find_on_paths(self.spec.executable, (self.spec.extra_paths)()) {
            return Ok((found, spec_args));
        }
        if let Some(pkg) = self.spec.npx_package
            && let Some(npx) = find_on_paths("npx", Vec::new())
        {
            let mut args = vec!["-y".to_string(), pkg.to_string()];
            args.extend(spec_args);
            return Ok((npx, args));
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
        let broker_executable = self.resolve_launch()?.0;
        let binding = CompanyOsBinding::from_environment().map_err(HarnessError::Protocol)?;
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
        Ok(Some(GovernedRuntime {
            binding,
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
            let broker = self.resolve_launch()?.0;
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

    async fn spawn_agent(
        &self,
        cwd: Option<&str>,
    ) -> Result<(Child, crate::StderrTail), HarnessError> {
        let company_launch = self.company_authorization().await;
        self.spawn_agent_with_context(cwd, company_launch.as_ref(), None, None)
    }

    fn spawn_agent_with_context(
        &self,
        cwd: Option<&str>,
        company_launch: Option<&CompanyOsLaunch>,
        governed_runtime: Option<&GovernedRuntime>,
        model: Option<&str>,
    ) -> Result<(Child, crate::StderrTail), HarnessError> {
        let (exe, args) = self.resolve_launch()?;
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
            for (name, value) in
                broker_environment(grant, &runtime.binding.run_capability_verifying_key)
            {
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
        Ok((child, stderr_tail))
    }

    /// Short-lived discovery run for [`Harness::commands`]: initialize, scan
    /// the response, then try one unauthenticated `session/new` and wait
    /// briefly for `available_commands_update`. Best-effort — an agent that
    /// refuses sessions before login still surfaces whatever the handshake
    /// advertised.
    async fn discover_commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        let (mut child, _stderr) = self.spawn_agent(None).await?;
        let (client, mut incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => RpcClient::new(stdin, stdout),
            _ => {
                shutdown_child(&mut child, self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let discovery = async {
            let init = client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            let mut commands = scan_available_commands(&init);
            if commands.is_empty() {
                let cwd = std::env::var("HOME").unwrap_or_else(|_| "/".into());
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
        let result = tokio::time::timeout(Duration::from_secs(10), discovery).await;
        shutdown_child(&mut child, self.kill_grace).await;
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
        let (mut child, _stderr) = self.spawn_agent(None).await?;
        let (client, _incoming) = match (child.stdin.take(), child.stdout.take()) {
            (Some(stdin), Some(stdout)) => RpcClient::new(stdin, stdout),
            _ => {
                shutdown_child(&mut child, self.kill_grace).await;
                return Err(HarnessError::Protocol("agent child has no stdio".into()));
            }
        };
        let discovery = async {
            client
                .request("initialize", initialize_params(self.spec.id))
                .await?;
            let cwd = std::env::var("HOME").unwrap_or_else(|_| "/".into());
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
            Ok::<Vec<Model>, HarnessError>(models)
        };
        let result = tokio::time::timeout(Duration::from_secs(10), discovery).await;
        shutdown_child(&mut child, self.kill_grace).await;
        match result {
            Ok(inner) => inner,
            Err(_) => Err(HarnessError::Protocol("model discovery timed out".into())),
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
    // the picker shows the curated label/ladder ("Opus 5") instead of the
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
        // ACP session/prompt owns a prompted turn until its response. Tool
        // completion, usage, and stream silence are not completion signals.
        true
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
        if self.executable.is_some() {
            return true;
        }
        if std::env::var_os(self.spec.env_override).is_some_and(|v| !v.is_empty()) {
            return true;
        }
        find_on_paths(self.spec.cli_executable, (self.spec.cli_extra_paths)()).is_some()
    }

    /// ACP is the source of truth: a short-lived probe reads the agent's
    /// advertised model list (cached on success). The spec's static catalog
    /// answers when the agent advertises nothing or the probe fails — and an
    /// absent binary still surfaces as NotInstalled, like before.
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        let launch = self.resolve_launch()?.0;
        // Provider discovery is not a governed run. Do not mint a durable
        // Company OS agent_run merely to populate a picker; the broker's
        // runtime grant is created only by `run` below.
        if let Some(provider) = self.governed_provider {
            let models = if !matches!(
                self.spec.id,
                HarnessId::OpenRouter | HarnessId::Pi | HarnessId::Omp
            ) {
                crate::governed_catalog::governed_static_catalog((self.spec.models)())
            } else if let Some(models) = self.models_cache.get() {
                models.clone()
            } else {
                match crate::compatible::discover_openrouter_free_models().await {
                    Ok(discovered) => {
                        let models = if self.spec.id == HarnessId::OpenRouter
                            && provider == HarnessId::Omp
                        {
                            crate::governed_catalog::openrouter_via_omp_catalog(discovered)
                        } else {
                            governed_catalog(self.spec.id, discovered)
                        };
                        let _ = self.models_cache.set(models.clone());
                        self.models_cache.get().cloned().unwrap_or(models)
                    }
                    Err(error) => {
                        tracing::debug!(
                            target: "zeron_harness::acp",
                            %error,
                            "governed OpenRouter free-model discovery unavailable; retaining the durable free-model router"
                        );
                        if self.spec.id == HarnessId::OpenRouter && provider == HarnessId::Omp {
                            crate::governed_catalog::openrouter_via_omp_catalog(Vec::new())
                        } else {
                            governed_catalog(self.spec.id, Vec::new())
                        }
                    }
                }
            };
            let provider = crate::runtime_policy::broker_provider_name(provider)
                .ok_or_else(|| HarnessError::Protocol("unsupported governed provider".into()))?;
            let provider_readiness =
                crate::runtime_policy::decorate_model_readiness(&launch, provider, models);
            let company_context = async {
                let binding = CompanyOsBinding::from_environment()?;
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
            return Ok(decorate_company_tenant_context(models, company_context));
        }
        if let Some(models) = self.models_cache.get() {
            return Ok(models.clone());
        }
        match self.discover_models().await {
            Ok(models) if !models.is_empty() => {
                let _ = self.models_cache.set(models.clone());
                Ok(self.models_cache.get().cloned().unwrap_or(models))
            }
            Ok(_) | Err(_) => Ok((self.spec.models)()),
        }
    }

    async fn commands(&self) -> Result<Vec<SlashCommand>, HarnessError> {
        if self.governed_provider.is_some() {
            self.resolve_launch()?;
            // Slash-command discovery is likewise advisory and must not
            // create a server-owned run outside an actual user turn.
            return Ok(Vec::new());
        }
        self.commands
            .get_or_try_init(|| self.discover_commands())
            .await
            .cloned()
    }

    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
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
        let (mut child, stderr_tail, governed_runtime) = self
            .spawn_run_agent(
                Some(&request.cwd),
                request.model.as_deref(),
                company_os_task_id,
                request_allow_subagents,
            )
            .await?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Protocol("agent child has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Protocol("agent child has no stdout".into()))?;
        let (client, incoming) = RpcClient::new(stdin, stdout);
        let (event_tx, event_rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(256);
        tokio::spawn(run_session(Session {
            child,
            client,
            incoming,
            event_tx,
            controls,
            request,
            harness: self.spec.id,
            agent_name: self.spec.display_name,
            prompt_transform: self.spec.prompt_transform,
            effort_values: self.spec.effort_values,
            interrupt_grace: self.interrupt_grace,
            kill_grace: self.kill_grace,
            stderr_tail,
            governed_runtime,
        }));

        Ok(futures::stream::unfold(event_rx, |mut rx| async move {
            rx.recv().await.map(|ev| (ev, rx))
        })
        .boxed())
    }
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

struct Session {
    child: Child,
    client: RpcClient,
    incoming: mpsc::Receiver<Incoming>,
    event_tx: mpsc::Sender<Result<AgentEvent, HarnessError>>,
    controls: RunControls,
    request: RunRequest,
    harness: HarnessId,
    agent_name: &'static str,
    prompt_transform: fn(Option<ReasoningLevel>, &str) -> String,
    effort_values: fn(Option<ReasoningLevel>, Option<&str>) -> Vec<&'static str>,
    interrupt_grace: Duration,
    kill_grace: Duration,
    stderr_tail: crate::StderrTail,
    governed_runtime: Option<GovernedRuntime>,
}

fn initialize_params(harness: HarnessId) -> Value {
    let mut capabilities = json!({
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
    });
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
fn config_option_sets(
    session_response: &Value,
    model: Option<&str>,
    efforts: &[&'static str],
    model_options: &serde_json::Map<String, Value>,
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
                let requested = model.map(cursor::strip_variant_suffix);
                requested
                    .and_then(|m| cursor::pick_model_id(m, efforts, &available))
                    .or_else(|| requested.and_then(|m| pick_model_value(m, &available, context_1m)))
                    .or_else(|| model.and_then(|m| pick_model_value(m, &available, context_1m)))
                    .map(Value::String)
            }
            // Unattended parity with the retired custom adapters (claude
            // bypassPermissions / codex approvalPolicy never): pick the
            // no-prompts mode when the agent offers one. claude-agent-acp
            // calls it `bypassPermissions`, codex-acp `agent-full-access`
            // (approvalPolicy "never" + danger-full-access sandbox).
            // Cursor instead exposes agent/plan/ask — those arrive as a
            // Traits "Mode" option and win when the run selected one.
            ("select", Some("mode")) => model_options
                .get("mode")
                .and_then(Value::as_str)
                .filter(|c| available.contains(c))
                .map(|c| Value::String(c.to_owned()))
                .or_else(|| {
                    [
                        "bypassPermissions",
                        "bypass_permissions",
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

/// Every model value the session's config options advertise, for refusal
/// messages — so a warrant failure names what WAS available instead of
/// leaving the operator to guess.
fn advertised_model_values(session_response: &Value) -> String {
    let values: Vec<&str> = session_response
        .get("configOptions")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter(|option| option.get("category").and_then(Value::as_str) == Some("model"))
                .flat_map(|option| {
                    option
                        .get("options")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|choice| choice.get("value").and_then(Value::as_str))
                })
                .collect()
        })
        .unwrap_or_default();
    if values.is_empty() {
        "none — the session listed no selectable model options".to_owned()
    } else {
        values.join(", ")
    }
}

/// Return the exact model-setting warrant advertised by an ACP session.
/// Governed Codex/Claude runs use this stricter seam instead of the family
/// fallback intended for older direct adapters: Company OS may receipt only
/// the model it can prove the provider accepted.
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

/// The events of one `session/update` notification, session-filtered.
fn session_update_events(params: &Value, session_id: &str, harness: HarnessId) -> Vec<AgentEvent> {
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
    map_update(update)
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
    let usage = res.as_ref().ok()?.get("usage")?;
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
fn stop_outcome(
    res: &Result<Value, HarnessError>,
    interrupted: bool,
    saw_output: bool,
) -> (DoneStatus, Option<String>, Option<ProviderErrorClass>) {
    if interrupted {
        return (DoneStatus::Interrupted, None, None);
    }
    match res {
        Ok(resp) => match resp.get("stopReason").and_then(Value::as_str) {
            Some("cancelled") => (DoneStatus::Interrupted, None, None),
            Some("refusal") => (
                DoneStatus::Errored,
                Some("The agent refused to continue.".to_owned()),
                None,
            ),
            // end_turn / max_tokens / max_turn_requests: the turn ended;
            // partial output is already in the doc.
            _ if saw_output => (DoneStatus::Completed, None, None),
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
    if status == DoneStatus::Completed {
        if let Some(native_actions) = native_actions
            && let Err(native_error) = ensure_native_actions_resolved(native_actions)
        {
            return (
                DoneStatus::Errored,
                Some(format!(
                    "Company OS native action evidence failed: {native_error}"
                )),
                true,
            );
        }
        if let Some(mcp_audit) = mcp_audit
            && let Err(audit_error) = mcp_audit.observe(&mut evidence)
        {
            return (
                DoneStatus::Errored,
                Some(format!(
                    "Company OS MCP receipt evidence failed: {audit_error}"
                )),
                true,
            );
        }
    }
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
            (status, error, false)
        }
        Err(receipt_error) => (
            DoneStatus::Errored,
            Some(format!("Company OS turn receipt failed: {receipt_error}")),
            true,
        ),
    }
}

fn company_os_authorization_required(harness: HarnessId, error: &HarnessError) -> bool {
    harness == HarnessId::CompanyOs
        && error.to_string().contains(
            "authorization required: verified principal lacks required scope company_os:tasks",
        )
}

fn company_os_review_url() -> String {
    let base = [
        "COMPANY_OS_DESKTOP_COMPANY_CONSOLE_URL",
        "HSM_COMPANY_CONSOLE_URL",
        "HSM_CONSOLE_URL",
    ]
    .into_iter()
    .find_map(env_non_empty)
    .unwrap_or_else(|| "http://127.0.0.1:3050".to_owned());
    company_os_review_url_for_base(&base)
}

fn company_os_review_url_for_base(base: &str) -> String {
    format!("{}/workspace/governance", base.trim_end_matches('/'))
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// One turn: `session/prompt` whose response (the `stopReason`) ends it.
fn prompt_turn(
    client: RpcClient,
    session_id: String,
    text: String,
) -> BoxFuture<'static, Result<Value, HarnessError>> {
    Box::pin(async move {
        client
            .request(
                "session/prompt",
                json!({
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": text }],
                }),
            )
            .await
    })
}

#[derive(Clone, Debug)]
struct AuthorizedNativeAction {
    action_id: uuid::Uuid,
    binding_digest: String,
    call: ToolCall,
}

#[derive(Clone, Debug)]
struct ObservedNativeAction {
    disposition: NativeActionDisposition,
    call: ToolCall,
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
    let (variable, invocation) = assignment.split_once(" = tool.")?;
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
    let canonical = if let Some(suffix) = tool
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
    if !lines.first()?.starts_with("[py] ") {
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
                NativeActionState::Observed(ObservedNativeAction { disposition, call }),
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
        NativeActionState::Observed(ObservedNativeAction { disposition, call }),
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
        // Cursor blocks the turn on plan approval; unattended parity means
        // accepting it and rendering the phases as a todo chip.
        CURSOR_CREATE_PLAN => {
            client.respond(&id, json!({ "outcome": { "outcome": "accepted" } }));
            cursor_todo_events(params, CURSOR_PLAN_CHIP)
        }
        CURSOR_UPDATE_TODOS => {
            let todos = params
                .get("todos")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            client.respond(
                &id,
                json!({ "outcome": { "outcome": "accepted", "todos": todos } }),
            );
            cursor_todo_events(params, CURSOR_TODOS_CHIP)
        }
        // Subagent tasks run inside cursor-agent; this only reports one
        // finished. Image generation has nowhere to land in a zeron session.
        CURSOR_TASK => {
            client.respond(&id, json!({ "outcome": { "outcome": "completed" } }));
            Vec::new()
        }
        CURSOR_GENERATE_IMAGE => {
            client.respond(
                &id,
                json!({ "outcome": { "outcome": "rejected", "reason": "zeron cannot render generated images" } }),
            );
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
            .runtime_action_status(&runtime.grant, reference.action_id)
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
            &runtime.grant,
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
) -> Vec<AgentEvent> {
    if method == CURSOR_ASK_QUESTION {
        ask_cursor_questions(client, id, params, request_input, open_questions);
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
        multi_select: false,
    };
    let client = client.clone();
    let request_input = std::sync::Arc::clone(request_input);
    // Pending questions block the agent — the quiet-settle must not read
    // that silence as a finished turn.
    let open_questions = std::sync::Arc::clone(open_questions);
    open_questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
        open_questions.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    });
    Vec::new()
}

/// Cursor's ACP extension methods (`https://cursor.com/docs/cli/acp`).
/// `ask_question` and `create_plan` BLOCK the agent until answered, so every
/// one of these gets a response even when zeron has nothing to do with it.
const CURSOR_ASK_QUESTION: &str = "cursor/ask_question";
const CURSOR_CREATE_PLAN: &str = "cursor/create_plan";
const CURSOR_UPDATE_TODOS: &str = "cursor/update_todos";
const CURSOR_TASK: &str = "cursor/task";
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

/// `cursor/ask_question` → the engine's input bridge. Unlike a permission
/// question this carries a LIST of questions, each with its own labelled
/// options and multi-select flag, and answers go back as option ids. Handled
/// in a subtask so the message loop keeps draining while the user decides;
/// a dropped resolver degrades to `cancelled`, never a silent pick.
fn ask_cursor_questions(
    client: &RpcClient,
    id: Value,
    params: &Value,
    request_input: &std::sync::Arc<RequestInputFn>,
    open_questions: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let asked = cursor_questions(params);
    if asked.is_empty() {
        client.respond(
            &id,
            json!({ "outcome": { "outcome": "skipped", "reason": "no answerable questions" } }),
        );
        return;
    }
    let client = client.clone();
    let request_input = std::sync::Arc::clone(request_input);
    let open_questions = std::sync::Arc::clone(open_questions);
    open_questions.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    tokio::spawn(async move {
        let answers = (request_input)(asked.iter().map(|q| q.question.clone()).collect())
            .await
            .unwrap_or_default();
        client.respond(&id, cursor_answer_outcome(&asked, &answers));
        open_questions.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    });
}

/// One `cursor/ask_question` entry: the zeron-side question plus what is
/// needed to answer it — the wire id, and the label→optionId table (zeron's
/// input bridge speaks labels, cursor expects option ids).
struct CursorQuestion {
    wire_id: String,
    question: UserInputQuestion,
    choices: Vec<(String, String)>,
}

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
                },
                choices,
            })
        })
        .collect()
}

/// Chosen labels → the `answered` outcome. Nothing recognisable coming back
/// (dropped resolver, unknown labels) degrades to `cancelled` so the agent
/// unblocks without zeron inventing a pick.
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
    let mut fut = prompt_like_request(client.clone(), method, params);
    let res = loop {
        tokio::select! {
            res = &mut fut => break res,
            inc = incoming.recv() => match inc {
                Some(Incoming::Request { id, method, params }) => {
                    handle_server_request(client, id, &method, &params);
                }
                Some(_) => {}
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
        if let Incoming::Request { id, method, params } = inc {
            handle_server_request(client, id, &method, &params);
        }
    }
    res
}

fn prompt_like_request(
    client: RpcClient,
    method: &'static str,
    params: Value,
) -> BoxFuture<'static, Result<Value, HarnessError>> {
    Box::pin(async move { client.request(method, params).await })
}

/// Track the liveness signals the blanket quiet-settle keys on: content
/// proves the turn produced something; an open tool call or a pending
/// question proves silence is legitimate.
fn track_turn_signals(
    ev: &AgentEvent,
    content_seen: &mut bool,
    open_tools: &mut std::collections::HashSet<String>,
) {
    match ev {
        AgentEvent::TextDelta { text } if !text.is_empty() => *content_seen = true,
        AgentEvent::ToolCall { id, .. } => {
            *content_seen = true;
            open_tools.insert(id.clone());
        }
        AgentEvent::ToolResult { id, .. } => {
            open_tools.remove(id);
        }
        _ => {}
    }
}

/// True for the session's terminal accounting frame: a `usage_update`
/// carrying `cost`, which claude-agent-acp derives once per turn from the
/// CLI's result message — the turn-is-over tell that survives even when the
/// prompt response itself is dropped (the starved-turn bug).
fn is_turn_end_cost_update(params: &Value, session_id: &str) -> bool {
    params.get("sessionId").and_then(Value::as_str) == Some(session_id)
        && params.get("update").is_some_and(|u| {
            u.get("sessionUpdate").and_then(Value::as_str) == Some("usage_update")
                && u.get("cost").is_some()
        })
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
        }
        self.offset = reader.stream_position().map_err(|error| {
            HarnessError::Protocol(format!("Company OS MCP audit position failed: {error}"))
        })?;
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
struct TurnReceiptEvidence {
    mcp_tools: std::collections::BTreeSet<String>,
    input_tokens: u64,
    output_tokens: u64,
    cost: Option<Value>,
    /// The turn produced something the user can see (text or tool activity).
    /// A "completed" turn without it is an empty provider response and must
    /// surface as an error, never as a silent green end.
    saw_output: bool,
}

impl TurnReceiptEvidence {
    fn observe_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } if !text.is_empty() => {
                self.saw_output = true;
            }
            AgentEvent::ToolResult { .. } => {
                self.saw_output = true;
            }
            AgentEvent::ToolCall {
                call: ToolCall::Mcp { server, tool, .. },
                ..
            } => {
                self.saw_output = true;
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

/// The per-run event loop: one task multiplexing agent messages, the pending
/// turn, the steering mailbox, the interrupt token, and consumer liveness.
async fn run_session(mut session: Session) {
    let terminal_tx = session.event_tx.clone();
    let governed_runtime = session.governed_runtime.take();
    let termination = run_session_inner(session, governed_runtime.as_ref()).await;
    if let Some(runtime) = governed_runtime.as_ref()
        && let Err(error) = runtime
            .binding
            .settle_runtime_run(
                &runtime.grant,
                termination,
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
        for event in terminal_settlement_failure_events(termination, &error) {
            let _ = terminal_tx.send(Ok(event)).await;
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
    governed_runtime: Option<&GovernedRuntime>,
) -> &'static str {
    let Session {
        mut child,
        client,
        mut incoming,
        event_tx,
        controls,
        request,
        harness,
        agent_name,
        prompt_transform,
        effort_values,
        interrupt_grace,
        kill_grace,
        stderr_tail,
        governed_runtime: _,
    } = session;
    let RunControls {
        request_input,
        mut steering,
        interrupt,
    } = controls;
    let request_input = std::sync::Arc::new(request_input);
    let mut mcp_audit = match McpCallAuditCursor::for_runtime(governed_runtime) {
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

    // ---- handshake + session (interruptible) ------------------------------
    let setup = async {
        let init = client
            .request("initialize", initialize_params(harness))
            .await?;
        let steer_ext = steering_supported(&init);
        let init_commands = scan_available_commands(&init);

        let mcp_servers = governed_mcp_servers(governed_runtime)?;
        let session_params = json!({ "cwd": request.cwd, "mcpServers": mcp_servers });
        let (session_id, session_response) = if let Some(resume) = &request.resume {
            let mut load = session_params.clone();
            load["sessionId"] = Value::String(resume.clone());
            match request_draining(&client, &mut incoming, "session/load", load).await {
                Ok(resp) => (resume.clone(), resp),
                // A missing/foreign session falls back to a fresh one.
                Err(e) => {
                    tracing::debug!(
                        target: "zeron_harness::acp",
                        "session/load failed (starting fresh): {e}"
                    );
                    let new = request_draining(
                        &client,
                        &mut incoming,
                        "session/new",
                        session_params.clone(),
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
            let new =
                request_draining(&client, &mut incoming, "session/new", session_params).await?;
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
        // Apply the run's model + effort + model options through the
        // session's advertised config options (ACP has no per-prompt model
        // field). Best-effort: a rejected set is logged, never fatal — the
        // agent's default runs.
        //
        // Cursor parameterized mode only lists parameters for the *current*
        // model. Set the model first, then apply optimize_for / effort / fast
        // against the refreshed configOptions in the response.
        let efforts = effort_values(request.reasoning, request.model.as_deref());
        let requested_model_value = request.model.as_deref().map(|model| {
            if harness == HarnessId::Omp {
                crate::runtime_policy::canonical_omp_model(model)
            } else {
                model.trim().to_owned()
            }
        });
        let requested_model = requested_model_value
            .as_deref()
            .map(cursor::strip_variant_suffix);
        let mut options_snapshot = session_response;
        let mut strict_model_config_id = None;
        if governed_runtime.is_some_and(|runtime| {
            matches!(runtime.grant.provider.as_str(), "codex" | "claude-code")
        }) {
            let requested = requested_model.ok_or_else(|| {
                HarnessError::Protocol(
                    "governed subscription run has no selected model warrant".into(),
                )
            })?;
            let (config_id, payload, already_selected) = exact_model_config_warrant(
                &options_snapshot,
                requested,
                &request.model_options,
            )
            .ok_or_else(|| {
                let advertised = advertised_model_values(&options_snapshot);
                HarnessError::Protocol(format!(
                    "governed model `{requested}` is not exactly advertised by {agent_name} \
                     (advertised: {advertised}); provider fallback is refused"
                ))
            })?;
            if !already_selected {
                let mut params = serde_json::Map::new();
                params.insert("sessionId".into(), session_id.clone().into());
                params.insert("configId".into(), config_id.clone().into());
                if let Some(payload) = payload.as_object() {
                    for (key, value) in payload {
                        params.insert(key.clone(), value.clone());
                    }
                }
                let response = request_draining(
                    &client,
                    &mut incoming,
                    "session/set_config_option",
                    Value::Object(params),
                )
                .await
                .map_err(|error| {
                    HarnessError::Protocol(format!(
                        "{agent_name} rejected governed model `{requested}`: {error}; provider fallback is refused"
                    ))
                })?;
                if response.get("configOptions").is_some() {
                    options_snapshot = response;
                }
            }
            strict_model_config_id = Some(config_id);
        }
        if harness == HarnessId::Cursor {
            let model_sets = config_option_sets(
                &options_snapshot,
                requested_model,
                &[],
                &serde_json::Map::new(),
            );
            if let Some((_, payload)) = model_sets.iter().find(|(id, _)| id == "model") {
                let mut params = serde_json::Map::new();
                params.insert("sessionId".into(), session_id.clone().into());
                params.insert("configId".into(), "model".into());
                if let Some(payload) = payload.as_object() {
                    for (k, v) in payload {
                        params.insert(k.clone(), v.clone());
                    }
                }
                match request_draining(
                    &client,
                    &mut incoming,
                    "session/set_config_option",
                    Value::Object(params),
                )
                .await
                {
                    Ok(resp) if resp.get("configOptions").is_some() => {
                        options_snapshot = resp;
                    }
                    Err(e) => {
                        tracing::debug!(
                            target: "zeron_harness::acp",
                            "session/set_config_option model rejected (agent default runs): {e}"
                        );
                    }
                    _ => {}
                }
            }
        }
        let mut option_sets = config_option_sets(
            &options_snapshot,
            requested_model,
            &efforts,
            &request.model_options,
        );
        let mut native_action_contract = NativeActionContract::PermissionMediated;
        if let Some(runtime) = governed_runtime {
            option_sets.retain(|(config_id, _)| {
                !config_id.eq_ignore_ascii_case("mode")
                    && !config_id.eq_ignore_ascii_case("permission_mode")
            });
            if let Some((config_id, payload)) =
                governed_permission_mode_set(&options_snapshot, &runtime.grant.provider)?
            {
                let expected_value =
                    payload
                        .get("value")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            HarnessError::Protocol(
                                "governed ACP mode selection has no exact value".into(),
                            )
                        })?;
                let mut params = serde_json::Map::new();
                params.insert("sessionId".into(), session_id.clone().into());
                params.insert("configId".into(), config_id.clone().into());
                if let Some(payload) = payload.as_object() {
                    for (key, value) in payload {
                        params.insert(key.clone(), value.clone());
                    }
                }
                let response = request_draining(
                    &client,
                    &mut incoming,
                    "session/set_config_option",
                    Value::Object(params),
                )
                .await
                .map_err(|error| {
                    HarnessError::Protocol(format!(
                        "{} rejected required governed mode `{expected_value}`: {error}",
                        runtime.grant.provider
                    ))
                })?;
                native_action_contract = verified_governed_native_contract(
                    &response,
                    &runtime.grant.provider,
                    &config_id,
                    expected_value,
                )?;
            }
        }
        for (config_id, payload) in option_sets {
            if (harness == HarnessId::Cursor && config_id == "model")
                || strict_model_config_id.as_deref() == Some(config_id.as_str())
            {
                continue;
            }
            let mut params = serde_json::Map::new();
            params.insert("sessionId".into(), session_id.clone().into());
            params.insert("configId".into(), config_id.clone().into());
            if let Some(payload) = payload.as_object() {
                for (k, v) in payload {
                    params.insert(k.clone(), v.clone());
                }
            }
            if let Err(e) = request_draining(
                &client,
                &mut incoming,
                "session/set_config_option",
                Value::Object(params),
            )
            .await
            {
                tracing::debug!(
                    target: "zeron_harness::acp",
                    "session/set_config_option {config_id}={payload} rejected (agent default runs): {e}"
                );
            }
        }
        Ok::<(String, bool, Vec<SlashCommand>, NativeActionContract), HarnessError>((
            session_id,
            steer_ext,
            init_commands,
            native_action_contract,
        ))
    };
    let (session_id, steer_ext, init_commands, native_action_contract) = tokio::select! {
        res = setup => match res {
            Ok(v) => v,
            Err(e) => {
                if company_os_authorization_required(harness, &e) {
                    let review_url = company_os_review_url();
                    let _ = event_tx
                        .send(Ok(AgentEvent::TextDelta {
                            text: format!(
                                "Authorization required before Company OS can create governed work.\n\n[Connect company authorization]({review_url})"
                            ),
                        }))
                        .await;
                    // The engine owns input request ids and the pending
                    // resolver map. Emitting an ACP-owned InputRequested
                    // here creates a chip the UI cannot answer, because the
                    // setup failure happens before ACP's live request loop.
                    // Stop the failed child first, then use the engine bridge
                    // so the operator can acknowledge the connection panel.
                    shutdown_child(&mut child, kill_grace).await;
                    let questions = vec![UserInputQuestion {
                        id: "company-os-authorization".to_owned(),
                        header: "Authorization required".to_owned(),
                        question: format!(
                            "Connect an owner or admin principal in Company OS, then relaunch this governed task.\n\n{review_url}"
                        ),
                        options: vec![
                            "Review in Company OS".to_owned(),
                            "Cancel governed work".to_owned(),
                        ],
                        multi_select: false,
                    }];
                    // Do not leave a failed run parked forever if the user
                    // closes the chat while the connection panel is visible.
                    tokio::select! {
                        _ = (request_input)(questions) => {}
                        _ = interrupt.cancelled() => {}
                    }
                    let _ = event_tx
                        .send(Ok(AgentEvent::Done {
                            status: DoneStatus::Interrupted,
                            result: None,
                            error: Some(
                                "Work stopped safely: Company OS authorization is required."
                                    .to_owned(),
                            ),
                            session_id: None,
                            error_class: None,
                        }))
                        .await;
                    return "cancelled";
                }
                // A child that dies before the handshake used to surface only
                // the RPC-side symptom ("transport closed") — its exit status
                // and stderr, both already in hand, were dropped, leaving
                // startup crashes undiagnosable (user report). When the child
                // is already gone, give the reader task a beat to drain the
                // pipe, then append the crash text; the Done carrying it is
                // journaled, so the cause survives for later inspection.
                let error = match child.try_wait() {
                    Ok(Some(status)) => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        format!(
                            "{e}; {}",
                            crate::crash_message(agent_name, Some(status), &stderr_tail)
                        )
                    }
                    _ => e.to_string(),
                };
                // A governed child is the Company OS broker: its bounded
                // stderr is authoritative provider-readiness output, not
                // ambient adapter noise. Include it in classification so a
                // brokered quota/reset refusal is not downgraded to `Other`.
                let error_class = Some(if governed_runtime.is_some() {
                    classify_provider_error(&HarnessError::Protocol(error.clone()))
                } else {
                    classify_provider_error(&e)
                });
                tracing::warn!(target: "zeron_harness::acp", %error, "agent setup failed");
                let _ = event_tx
                    .send(Ok(AgentEvent::Done {
                        status: DoneStatus::Errored,
                        result: None,
                        error: Some(error),
                        session_id: None,
                        error_class,
                    }))
                    .await;
                shutdown_child(&mut child, kill_grace).await;
                return "error";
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
            shutdown_child(&mut child, kill_grace).await;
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
        shutdown_child(&mut child, kill_grace).await;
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
        shutdown_child(&mut child, kill_grace).await;
        return "error";
    }

    // ---- main loop --------------------------------------------------------
    let initial_prompt = crate::skills::prompt_with_index(Path::new(&request.cwd), &request.prompt);
    let mut turn: Option<BoxFuture<'static, Result<Value, HarnessError>>> = Some(prompt_turn(
        client.clone(),
        session_id.clone(),
        prepare_session_prompt(
            harness,
            governed_runtime.is_some(),
            prompt_transform,
            request.reasoning,
            &initial_prompt,
        ),
    ));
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
    let mut interrupted = false;
    let mut governed_receipt_failed = false;
    let mut governed_turn_sequence = 0_u64;
    let mut interrupt_sent = false;
    let mut done_current = false;
    let mut done_after_interrupt = false;
    let mut escalation: Option<tokio::task::JoinHandle<()>> = None;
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
    // Deterministic turn-end hint (claude-agent-acp, verified against
    // 0.66.0): the adapter derives exactly one cost-bearing `usage_update`
    // per turn from the CLI's terminal result — INCLUDING turns whose
    // prompt response it then drops (the starve above; the cost frame and
    // the response share a timestamp in every healthy trace). While our
    // prompt is outstanding, that update means the turn is already over:
    // give the real response a short head start (it lands within
    // milliseconds when it lands at all), then settle via the recovery arm.
    // This is what keeps a dropped reply's stuck-Working window near zero
    // instead of watchdog-length. Gated to Claude — the one adapter whose
    // cost semantics are verified end-of-turn-only.
    const COST_HINT_GRACE: Duration = Duration::from_secs(1);
    let cost_hint_enabled = false;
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
    let quiet_settle: Option<Duration> = None;
    let mut last_update_at = tokio::time::Instant::now();
    let mut turn_content_seen = false;
    // A steering injection makes the cost hint unsafe for the REST of the
    // turn: the adapter emits a cost-bearing usage_update for the injected
    // message itself, mid-turn, indistinguishable in shape from the
    // terminal one (verified against 0.66.0 — premature Done exactly one
    // grace after injection). Steered turns settle off their real response
    // (healthy in every trace); the engine's quiesce watchdog backstops
    // them (the quiet settle used to, before the Claude exemption above).
    let mut steered_this_turn = false;
    let mut open_tools: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut turn_receipt = TurnReceiptEvidence::default();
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

    'main: loop {
        tokio::select! {
            res = async { turn.as_mut().expect("guarded by if").await }, if turn.is_some() => {
                turn = None;
                starve_deadline = None;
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
                    if interrupted {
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
                                governed_runtime,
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
                            let events = if method == "session/update" {
                                session_update_events(&params, &session_id, harness)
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
                                governed_runtime,
                                &native_actions,
                                &event_tx,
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
                if let Some(usage) = usage_from_response(&res)
                    {
                        turn_receipt.observe_event(&usage);
                        if !send(&event_tx, usage).await {
                            break 'main;
                        }
                    }
                let (status, error, error_class) = stop_outcome(&res, interrupted, turn_receipt.saw_output);
                let (status, error, receipt_failed) = governed_turn_outcome(
                    governed_runtime,
                    status,
                    error,
                    &mut governed_turn_sequence,
                    &turn_receipt,
                    mcp_audit.as_mut(),
                    Some(&native_actions),
                )
                .await;
                governed_receipt_failed |= receipt_failed;
                done_current = true;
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
                if interrupted || res.is_err() || status != DoneStatus::Completed {
                    break 'main;
                }
                if governed_runtime.is_some() {
                    break 'main;
                }
                // Persistent session: a queued steer becomes the next turn;
                // otherwise stay alive for the mailbox — the caller owns
                // teardown (mirrors the codex harness).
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
                    done_current = false;
                    turn_content_seen = false;
                    steered_this_turn = false;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::default();
                    last_update_at = tokio::time::Instant::now();
                    turn = Some(prompt_turn(client.clone(), session_id.clone(), text));
                } else if !steering_open {
                    break 'main;
                }
            },

            inc = incoming.recv() => match inc {
                Some(Incoming::Notification { method, params }) => {
                    if let Err(error) = settle_authorized_native_action(
                        governed_runtime,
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
                    // Turn-end cost hint (see COST_HINT_GRACE above): arm the
                    // fast settle when the turn's terminal accounting frame
                    // arrives with our prompt still unsettled.
                    if cost_hint_enabled
                        && turn.is_some()
                        && !interrupted
                        && !steered_this_turn
                        // An in-flight steering call means an injection cost
                        // frame may already be on the wire ahead of its
                        // response (select order is not the pipe order).
                        && steering_call.is_none()
                        && starve_deadline.is_none()
                        && method == "session/update"
                        && is_turn_end_cost_update(&params, &session_id)
                    {
                        tracing::debug!(
                            target: "zeron_harness::acp",
                            "turn-end cost update observed with the prompt \
                             unsettled; arming fast settle"
                        );
                        starve_deadline =
                            Some(tokio::time::Instant::now() + COST_HINT_GRACE);
                    }
                    // Other notifications (other sessions, agent noise) are
                    // tolerated by design.
                    let mut events = if method == "session/update" {
                        session_update_events(&params, &session_id, harness)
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
                                    governed_runtime,
                                    *status,
                                    error.take(),
                                    &mut governed_turn_sequence,
                                    &turn_receipt,
                                    mcp_audit.as_mut(),
                                    Some(&native_actions),
                                )
                                .await;
                            *status = checked_status;
                            *error = checked_error;
                            governed_receipt_failed |= receipt_failed;
                        }
                    }
                    for ev in events {
                        turn_receipt.observe_event(&ev);
                        track_turn_signals(&ev, &mut turn_content_seen, &mut open_tools);
                        if !send(&event_tx, ev).await {
                            break 'main;
                        }
                    }
                    if governed_receipt_failed {
                        break 'main;
                    }
                }
                Some(Incoming::Request { id, method, params }) => {
                    for ev in handle_server_request_live(
                        &client,
                        id,
                        &method,
                        &params,
                        &request_input,
                        &open_questions,
                        governed_runtime,
                        &native_actions,
                        &event_tx,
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
                        let (status, error, error_class) = stop_outcome(&res, interrupted, turn_receipt.saw_output);
                        let (status, error, receipt_failed) = governed_turn_outcome(
                            governed_runtime,
                            status,
                            error,
                            &mut governed_turn_sequence,
                            &turn_receipt,
                            mcp_audit.as_mut(),
                            Some(&native_actions),
                        )
                        .await;
                        governed_receipt_failed |= receipt_failed;
                        done_current = true;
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
                if interrupted {
                    // The run is winding down; the steer is abandoned like
                    // any queued steer at interrupt.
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
                        steered_this_turn = true;
                        // The injection proves the turn is LIVE: any settle
                        // deadline armed off a cost frame that raced this
                        // response is invalid evidence.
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
                                    if let Err(error) = settle_authorized_native_action(
                                        governed_runtime,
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
                                    let events = if method == "session/update" {
                                        session_update_events(&params, &session_id, harness)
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
                                        governed_runtime,
                                        &native_actions,
                                        &event_tx,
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
                    done_current = false;
                    turn_content_seen = false;
                    steered_this_turn = false;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::default();
                    last_update_at = tokio::time::Instant::now();
                    turn = Some(prompt_turn(client.clone(), session_id.clone(), text));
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
                    done_current = false;
                    turn_content_seen = false;
                    steered_this_turn = false;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::default();
                    last_update_at = tokio::time::Instant::now();
                    turn = Some(prompt_turn(client.clone(), session_id.clone(), text));
                } else if turn.is_none() && !steering_open {
                    // Mailbox closed while the flush waited: nothing left.
                    break 'main;
                }
            },

            // BLANKET quiet settle (see `quiet_settle` above), adapter-
            // agnostic: content streamed, every tool resolved, no question
            // pending, stream quiet past the window with the prompt still
            // unsettled. Feeds the recovery arm below by expiring its
            // deadline — one settle path for all three evidence sources.
            _ = tokio::time::sleep_until(
                last_update_at + quiet_settle.unwrap_or_default()
            ), if quiet_settle.is_some()
                && starve_deadline.is_none()
                && turn.is_some()
                && !interrupted
                && turn_content_seen
                && open_tools.is_empty()
                && open_questions.load(std::sync::atomic::Ordering::SeqCst) == 0 =>
            {
                tracing::warn!(
                    target: "zeron_harness::acp",
                    quiet_ms = quiet_settle.unwrap_or_default().as_millis() as u64,
                    "turn quiet past the settle window with completed output; \
                     treating the prompt response as dropped"
                );
                starve_deadline = Some(tokio::time::Instant::now());
            },

            // Starved-turn recovery: the grace elapsed with the prompt still
            // unsettled after turn-end evidence — the turn's terminal cost
            // frame (COST_HINT_GRACE, ~immediate), a steering call answered
            // noRunningTurn (STARVE_GRACE), or the blanket quiet settle
            // above. Close the dead turn out
            // with a Done — its output already streamed as session/updates
            // and its text was delivered via the CLI's own queue — then
            // promote any queued steer to a fresh prompt, which settles
            // normally on a now-idle agent (verified against the real
            // adapter).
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
                    governed_runtime,
                    DoneStatus::Completed,
                    None,
                    &mut governed_turn_sequence,
                    &turn_receipt,
                    mcp_audit.as_mut(),
                    Some(&native_actions),
                )
                .await;
                governed_receipt_failed |= receipt_failed;
                done_current = true;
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
                    done_current = false;
                    turn_content_seen = false;
                    steered_this_turn = false;
                    open_tools.clear();
                    turn_receipt = TurnReceiptEvidence::default();
                    last_update_at = tokio::time::Instant::now();
                    turn = Some(prompt_turn(client.clone(), session_id.clone(), text));
                } else if !steering_open {
                    // Mirror the normal turn-settled exit: mailbox closed
                    // and nothing left to run — the session is over.
                    break 'main;
                }
            },

            steer = steering.recv(), if steering_open && !interrupted => match steer {
                Some(msg) => {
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
                        && !cost_hint_enabled
                        && (!open_tools.is_empty()
                            || last_update_at.elapsed() < BUSY_RECENT)
                    {
                        // Mid self-continued turn (see BUSY_RECENT above):
                        // cancel it rather than prompt into the starve.
                        //
                        // Claude skips this branch ON PURPOSE and prompts
                        // straight in — its NATIVE semantics: the CLI queues
                        // the message and folds it into the running turn (no
                        // work lost, verified from live session data). The
                        // adapter drops that prompt's reply, and the
                        // cost-frame settle reconstructs it ~1s after the
                        // merged turn really ends. Only adapters with no
                        // verified turn-end frame pay the cancel.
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
                        done_current = false;
                        turn_content_seen = false;
                        steered_this_turn = false;
                        open_tools.clear();
                        turn_receipt = TurnReceiptEvidence::default();
                        last_update_at = tokio::time::Instant::now();
                        turn = Some(prompt_turn(client.clone(), session_id.clone(), text));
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
                        // No extension (Grok today): turn-boundary delivery.
                        queued_steers.push_back(text);
                    }
                }
                None => {
                    steering_open = false;
                    if turn.is_none() && queued_steers.is_empty() {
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
                    if let Some(pid) = child.id() {
                        escalation = Some(tokio::spawn(async move {
                            tokio::time::sleep(interrupt_grace).await;
                            send_signal(pid, Signal::Term);
                            tokio::time::sleep(kill_grace).await;
                            send_signal(pid, Signal::Kill);
                        }));
                    }
                } else {
                    // Idle between turns: nothing to cancel — the terminal
                    // bookkeeping below still guarantees Done { Interrupted }.
                    break 'main;
                }
            },

            _ = event_tx.closed() => break 'main,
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
        } else if !interrupted && !done_current {
            // A child killed mid-turn must not read as a silent success.
            let status = child.try_wait().ok().flatten();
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

    // Escalation dies BEFORE the child is reaped: after `shutdown_child`
    // waits the pid, a still-armed SIGTERM/SIGKILL timer would fire at a
    // freed (reusable) pid.
    if let Some(handle) = escalation {
        handle.abort();
    }
    shutdown_child(&mut child, kill_grace).await;
    if governed_receipt_failed {
        "error"
    } else if interrupted {
        "cancelled"
    } else if done_current {
        "success"
    } else {
        "error"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::{TodoItem, ToolCall};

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
                 if [ \"$1\" = \"--readiness\" ]; then\n\
                   printf '%s\\n' '{{\"schema\":\"hsm.company_os.provider_readiness.v1\",\"harness\":\"omp\",\"model\":\"openai-codex/gpt-5.4-mini\",\"status\":\"quota_exhausted\",\"message\":\"Codex subscription usage is exhausted\",\"retryAt\":\"2026-08-23T03:48:54+00:00\"}}'\n\
                   exit 0\n\
                 fi\n\
                 printf launched > '{}'\n\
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
        assert!(!provider_launch_marker.exists());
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
        let names: Vec<_> = broker_environment(&grant, &[7; 32])
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(names.contains(&"COMPANY_OS_BROKER_PROVIDER".to_owned()));
        assert!(names.contains(&"COMPANY_OS_BROKER_RUN_ID".to_owned()));
        assert!(names.contains(&"COMPANY_OS_BROKER_MODEL".to_owned()));
        assert!(names.contains(&"HSM_RUN_CAPABILITY_VERIFYING_KEY".to_owned()));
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
        let models = harness.models().await.expect("governed catalog is static");
        assert_eq!(models.len(), 2);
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
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().expect("tempdir");
        let run_id = "00000000-0000-4000-8000-000000000002";
        let path = root.path().join(format!("{run_id}.mcp.jsonl"));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("audit file");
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
    fn empty_provider_turn_fails_loudly_instead_of_ending_green() {
        let settled = Ok(json!({ "stopReason": "end_turn" }));
        // A turn that streamed output completes normally.
        let (status, error, _) = stop_outcome(&settled, false, true);
        assert_eq!(status, DoneStatus::Completed);
        assert!(error.is_none());
        // The same settlement with zero visible events is an error the user
        // can act on, not a silent green end.
        let (status, error, class) = stop_outcome(&settled, false, false);
        assert_eq!(status, DoneStatus::Errored);
        assert!(error.unwrap().contains("without producing any output"));
        assert_eq!(class, Some(ProviderErrorClass::Other));
        // Interruption and refusal keep their own outcomes regardless.
        let (status, ..) = stop_outcome(&settled, true, false);
        assert_eq!(status, DoneStatus::Interrupted);
        let refused = Ok(json!({ "stopReason": "refusal" }));
        let (status, error, _) = stop_outcome(&refused, false, false);
        assert_eq!(status, DoneStatus::Errored);
        assert!(error.unwrap().contains("refused"));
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
            vec!["Opus 5", "Fable 5", "Sonnet 5", "Haiku 4.5"]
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
                            done: true
                        },
                        TodoItem {
                            text: "Add auth".into(),
                            done: false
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
        let started = session_update_events(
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
            ),
            started
        );

        let completed = session_update_events(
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
        assert!(spec.npx_package.is_none());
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
        assert!(spec.npx_package.is_none());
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
        assert_eq!(read.targets, vec!["/workspace/project/src/lib.rs"]);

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
        for command in [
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
