//! zeron-rpc — the typed control plane (UiRpc / ControlRpc) over WebSocket + in-memory
//! transports, plus the device-room relay transport ({s,k,to,from} frames — [`device_room`]).
//!
//! Framing: ndjson envelopes, one JSON object per WebSocket text message (or per line on
//! byte transports), matching the shape of zeron's Effect RPC without the Effect runtime:
//!
//! - client → server: `{id, method, params}` to invoke, `{id, cancel: true}` to stop a stream;
//! - server → client: `{id, ok}` / `{id, err}` for unary calls,
//!   `{id, item}`* then `{id, done: true}` (or `{id, err}`) for streams.
//!
//! The server dispatches into an [`RpcService`]; the [`RpcClient`] offers `call` and
//! `subscribe`. Both ends run over any pair of string channels, so the in-memory transport
//! ([`memory_client`]) exercises the exact same code path as the WebSocket one.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

mod agent_adaptation;
mod agent_builder;
pub mod auth;
mod client;
mod desktop_control;
pub mod device;
pub mod device_room;
mod server;
pub mod telemetry;

pub use agent_adaptation::{
    AgentAdaptMessage, AgentConfigurationDraft, CompanyAgentChangeProposal,
    ProposeCompanyAgentChangeParams,
};
pub use agent_builder::*;
pub use client::{RpcClient, RpcSubscription, connect_ws, connect_ws_with_token};
pub use desktop_control::*;
// Both modules are still skeletons (wave 1); the globs are kept so the
// device/telemetry units land their types without touching this file again.
#[allow(unused_imports)]
pub use device::*;
pub use device_room::{
    DeviceFrameHeader, DeviceLink, HostRelay, HostRelayConfig, LinkCache, LinkCacheConfig,
    NudgeHandler, PeerLiveness, PeerLivenessProbe, StaticToken, TokenError, TokenSource,
    decode_device_frame, device_room_ws_url, encode_device_frame,
};
pub use server::{serve_connection, serve_ws_listener, serve_ws_listener_with_token};
#[allow(unused_imports)]
pub use telemetry::*;

/// RPC method names — single source of truth for both ends.
/// Full surface: docs/research/feature-inventory.md §2.
pub mod methods {
    /// Local engine's immutable outside-agent command guard version and device.
    pub const OUTSIDE_AGENT_CAPABILITIES: &str = "OutsideAgentCapabilities";
    /// Await the local shared cockpit.refresh action and return its evidenced readiness.
    pub const READ_COMPANY_CONTROL: &str = "ReadCompanyControl";
    /// Invoke one fixed shared desktop action. Host paths and command arguments are forbidden.
    pub const INVOKE_COMPANY_CONTROL_ACTION: &str = "InvokeCompanyControlAction";
    /// Read-only, secret-free projection of the canonical Company OS extension
    /// registry for the configured company.
    pub const LIST_COMPANY_EXTENSIONS: &str = "ListCompanyExtensions";
    /// Execute an epoch-fenced Company OS lifecycle command and return the
    /// fresh secret-free extension catalog.
    pub const TRANSITION_COMPANY_EXTENSION: &str = "TransitionCompanyExtension";
    /// Stage a signed extension artifact, or stage an update fenced against
    /// the currently installed version. Company OS remains the install/trust
    /// authority; the desktop only forwards the governed command.
    pub const ADMIT_COMPANY_EXTENSION: &str = "AdmitCompanyExtension";
    /// Inspect one extension version through Company OS' authenticated,
    /// secret-free projection.
    pub const INSPECT_COMPANY_EXTENSION: &str = "InspectCompanyExtension";
    /// Discover extensions and available updates from the Company OS store.
    pub const LIST_COMPANY_EXTENSION_STORE: &str = "ListCompanyExtensionStore";
    /// Read Company OS extension health and configuration findings.
    pub const GET_COMPANY_EXTENSION_DOCTOR: &str = "GetCompanyExtensionDoctor";
    /// Read bounded diagnostics for one extension version.
    pub const GET_COMPANY_EXTENSION_DEBUG: &str = "GetCompanyExtensionDebug";
    /// Enter or leave the server-governed extension runtime safe mode.
    pub const SET_COMPANY_EXTENSION_SAFE_MODE: &str = "SetCompanyExtensionSafeMode";
    /// List the host-mediated MCP connector declarations for one extension.
    pub const LIST_COMPANY_EXTENSION_MCP: &str = "ListCompanyExtensionMcp";
    /// Register a host-mediated MCP connector declaration.
    pub const DECLARE_COMPANY_EXTENSION_MCP: &str = "DeclareCompanyExtensionMcp";
    /// Register a WASI hostcall or declarative GPUI contribution.
    pub const DECLARE_COMPANY_EXTENSION_CONTRIBUTION: &str = "DeclareCompanyExtensionContribution";
    /// Link a development extension source tree while development mode is enabled.
    pub const LINK_COMPANY_EXTENSION_DEV: &str = "LinkCompanyExtensionDev";
    /// Report a runtime crash; Company OS may quarantine crash-looping versions.
    pub const REPORT_COMPANY_EXTENSION_CRASH: &str = "ReportCompanyExtensionCrash";
    /// Read the Company OS ledger projection used by the native home.
    pub const READ_COMPANY_HOME: &str = "ReadCompanyHome";
    pub const READ_COMPANY_INBOX: &str = "ReadCompanyInbox";
    pub const READ_OPERATIONAL_HEALTH: &str = "ReadOperationalHealth";
    /// Read the secret-free, server-evidenced guided first-run projection.
    /// The engine resolves the protected active-company binding on every call
    /// so browser onboarding completed after app launch is visible immediately.
    pub const READ_COMPANY_FIRST_RUN: &str = "ReadCompanyFirstRun";
    /// Read current priorities from the host-configured repository's Beads ledger.
    pub const READ_REPOSITORY_BEADS: &str = "ReadRepositoryBeads";
    /// Read only the configured company's verified identity. Company settings,
    /// local paths, webhook URLs and credentials never cross this boundary.
    pub const READ_COMPANY_IDENTITY: &str = "ReadCompanyIdentity";
    /// Read the authenticated human member's reviewed working preferences.
    /// The engine derives the subject from the verified Company OS principal;
    /// the renderer cannot choose another member.
    pub const READ_HUMAN_WORKING_PREFERENCES: &str = "ReadHumanWorkingPreferences";
    /// Append a human-reviewed working-preference event for the authenticated
    /// member. The API remains the authority for valid transitions.
    pub const APPEND_HUMAN_WORKING_PREFERENCE: &str = "AppendHumanWorkingPreference";
    /// Secret-free projection of the authenticated human's outside-agent connections.
    pub const READ_OUTSIDE_AGENTS: &str = "ReadOutsideAgents";
    /// Revoke one outside-agent grant; Company OS verifies owner/admin authority.
    pub const REVOKE_OUTSIDE_AGENT: &str = "RevokeOutsideAgent";
    /// Read one task through the authenticated company-scoped record route.
    /// Returns bounded public fields and run status, never logs or tool payloads.
    pub const READ_COMPANY_TASK_DETAIL: &str = "ReadCompanyTaskDetail";
    /// Read the ranked, evidence-backed Outcome Radar used by the native
    /// Company OS Pulse surface.
    pub const READ_COMPANY_PULSE: &str = "ReadCompanyPulse";
    /// Run one bounded, tenant-scoped, read-only PPL query against the
    /// disposable Company OS trace projection. Authentication stays in the
    /// native engine and never crosses into the GPUiX renderer.
    pub const QUERY_COMPANY_TRACES: &str = "QueryCompanyTraces";
    /// Stream bounded, sanitized in-progress span metadata for the configured
    /// company. Credentials remain in the native engine.
    pub const WATCH_COMPANY_TRACES: &str = "WatchCompanyTraces";
    /// Read the server-authoritative, tenant-bound run story used by the
    /// conversational trace debugger. This is evidence only and never mutates
    /// run history.
    pub const READ_COMPANY_RUN_STORY: &str = "ReadCompanyRunStory";
    /// Read bounded, server-owned semantic Surfaces for one company run.
    pub const READ_COMPANY_RUN_SURFACES: &str = "ReadCompanyRunSurfaces";
    /// Compile and operate interactive visuals through the selected company authority.
    pub const COMPANY_OPENUI: &str = "CompanyOpenUI";
    /// Resolve one stored Surface workspace request, apply the desktop's
    /// local operation grant, and record the operator's action.
    pub const ACTIVATE_COMPANY_SURFACE_WORKSPACE_REQUEST: &str =
        "ActivateCompanySurfaceWorkspaceRequest";
    /// Read the ordered workflow-frame timeline for one Company OS run.
    pub const READ_COMPANY_RUN_TIMELINE: &str = "ReadCompanyRunTimeline";
    /// Compare two workflow frames from one run through the authoritative API.
    pub const READ_COMPANY_RUN_DIFF: &str = "ReadCompanyRunDiff";
    /// Preview a governed rewind, fork, or replay without executing it.
    pub const PREVIEW_COMPANY_RUN_OPERATION: &str = "PreviewCompanyRunOperation";
    /// Read repeated, enacted human decision overrides as a bounded,
    /// evidence-only desktop projection. This method never proposes,
    /// promotes, or changes policy.
    pub const READ_COMPANY_RECURRING_OVERRIDES: &str = "ReadCompanyRecurringOverrides";
    /// Read the bounded, sanitized activity projection for one chat/run.
    pub const READ_COMPANY_ACTIVITY: &str = "ReadCompanyActivity";
    /// Append one typed AgentChat input without invoking a model. The server
    /// may create and return a thread when `threadId` is omitted.
    pub const ENQUEUE_COMPANY_CHAT: &str = "EnqueueCompanyChat";
    /// Obtain one response over the pending AgentChat inputs for `threadId`.
    pub const OBTAIN_COMPANY_CHAT: &str = "ObtainCompanyChat";
    /// Durable Zeron group rooms over Company OS channels and agent-owned tasks.
    pub const LIST_COMPANY_AGENT_GROUPS: &str = "ListCompanyAgentGroups";
    pub const CREATE_COMPANY_AGENT_GROUP: &str = "CreateCompanyAgentGroup";
    pub const READ_COMPANY_AGENT_GROUP: &str = "ReadCompanyAgentGroup";
    pub const SEND_COMPANY_AGENT_GROUP_TURN: &str = "SendCompanyAgentGroupTurn";
    /// Stream sanitized activity rows; raw inputs and reasoning never cross.
    pub const WATCH_COMPANY_ACTIVITY: &str = "WatchCompanyActivity";
    /// List one bounded directory beneath the server-configured company
    /// workspace root. The renderer can never select an absolute host path.
    pub const LIST_WORKSPACE_FILES: &str = "ListWorkspaceFiles";
    /// Read one file beneath the server-configured company workspace root.
    /// Distinct from the device-local [`READ_WORKSPACE_FILE`]: sharing that
    /// wire name let the Company OS surface claim every local file read.
    pub const READ_COMPANY_WORKSPACE_FILE: &str = "ReadCompanyWorkspaceFile";
    /// Submit a governed edit to one company workspace file (see
    /// [`READ_COMPANY_WORKSPACE_FILE`] for why it is not `WriteWorkspaceFile`).
    pub const WRITE_COMPANY_WORKSPACE_FILE: &str = "WriteCompanyWorkspaceFile";
    /// Read one bounded, digest-verified Company OS evidence artifact.
    pub const READ_COMPANY_EVIDENCE: &str = "ReadCompanyEvidence";
    /// Accept an advisory follow-up through Company OS' task/action route.
    pub const ACCEPT_COMPANY_FOLLOW_UP: &str = "AcceptCompanyFollowUp";
    /// Accept or dismiss one Pulse opportunity through canonical Company OS
    /// task creation and decision routes.
    pub const DECIDE_COMPANY_PULSE: &str = "DecideCompanyPulse";
    /// Read the sanitized Company OS workforce roster (`company_agents`).
    /// Read-only projection: adapter configs never cross.
    pub const READ_COMPANY_AGENTS: &str = "ReadCompanyAgents";
    /// Read the imported, secret-free Company OS skill catalog.
    pub const READ_COMPANY_SKILLS: &str = "ReadCompanySkills";
    /// Read connector templates and redacted linked-account identities.
    /// Read the configured local computer adapter without performing input.
    pub const GET_COMPANY_DESKTOP_CONTROL_STATUS: &str = "GetCompanyDesktopControlStatus";
    pub const READ_COMPANY_CONNECTORS: &str = "ReadCompanyConnectors";
    pub const READ_COMPANY_BUSINESS_CARDS: &str = "ReadCompanyBusinessCards";
    pub const READ_COMPANY_SOURCE_SYNC: &str = "ReadCompanySourceSync";
    /// Read sign-in availability without starting OAuth or allocating a callback.
    pub const READ_COMPANY_CONNECTOR_SIGN_IN_SETUP: &str = "ReadCompanyConnectorSignInSetup";
    /// Begin company-owned OAuth and return only the provider approval URL.
    pub const START_COMPANY_CONNECTOR_SIGN_IN: &str = "StartCompanyConnectorSignIn";
    /// Advance the native callback and return redacted connection progress.
    pub const READ_COMPANY_CONNECTOR_SIGN_IN: &str = "ReadCompanyConnectorSignIn";
    /// Cancel a pending company-owned OAuth session.
    pub const CANCEL_COMPANY_CONNECTOR_SIGN_IN: &str = "CancelCompanyConnectorSignIn";
    /// Ask Company OS for a provider-scoped, secret-free Executor browser URL.
    /// The desktop opens the returned loopback URL; provider credentials never
    /// cross the RPC boundary.
    pub const GET_COMPANY_EXECUTOR_CONNECT_URL: &str = "GetCompanyExecutorConnectUrl";
    /// Read the current count of Executor connections for one integration.
    /// Zeron compares this with the handoff baseline and never receives
    /// provider credentials or token material.
    pub const READ_COMPANY_EXECUTOR_CONNECTIONS: &str = "ReadCompanyExecutorConnections";
    /// Sync one provider namespace from Executor into the Company OS connector
    /// projection, then return the fresh redacted connector snapshot.
    pub const SYNC_COMPANY_EXECUTOR_CONNECTOR: &str = "SyncCompanyExecutorConnector";
    /// Read the connector catalog as rows: platform built-ins plus the MCP
    /// servers this company registered, each with its discovered tools and
    /// their governance state.
    pub const READ_COMPANY_MCP_REGISTRY: &str = "ReadCompanyMcpRegistry";
    /// Register one MCP server in the company's connector catalog. The desktop
    /// sends an endpoint and a credential *reference*; secret values never
    /// cross this boundary.
    pub const ADD_COMPANY_CONNECTOR: &str = "AddCompanyConnector";
    /// Run `tools/list` against one registered MCP server. Everything it
    /// advertises is recorded unvetted and propose-only.
    pub const DISCOVER_COMPANY_MCP_TOOLS: &str = "DiscoverCompanyMcpTools";
    /// Promote, block, or return one discovered tool to the unvetted default.
    /// Promotion is the operator act that makes an MCP tool runnable.
    pub const PROMOTE_COMPANY_MCP_TOOL: &str = "PromoteCompanyMcpTool";
    /// Search the published MCP server directory. Read-only, and the desktop
    /// never receives credentials — only what a server publishes about itself.
    pub const SEARCH_COMPANY_MCP_DIRECTORY: &str = "SearchCompanyMcpDirectory";
    /// Install one directory entry as a company connector. The desktop sends
    /// the registry identifier; Company OS resolves where it connects.
    pub const INSTALL_COMPANY_MCP_CONNECTOR: &str = "InstallCompanyMcpConnector";
    /// Trust the exact pinned source digest for an installed MCP server.
    pub const TRUST_COMPANY_MCP_CONNECTOR: &str = "TrustCompanyMcpConnector";
    /// Resolve the connector's secret reference or start its external OAuth lane.
    pub const AUTHENTICATE_COMPANY_MCP_CONNECTOR: &str = "AuthenticateCompanyMcpConnector";
    /// Establish and retain a live MCP session after trust and authentication.
    pub const CONNECT_COMPANY_MCP_CONNECTOR: &str = "ConnectCompanyMcpConnector";
    /// Read human world governance: current definitions, grants, approvals and public history.
    pub const READ_COMPANY_WORLD: &str = "ReadCompanyWorld";
    /// Submit a constrained human world decision; preserve structured refusal receipts.
    pub const MUTATE_COMPANY_WORLD: &str = "MutateCompanyWorld";
    /// Read the bounded provider-neutral workflow catalog and one selected
    /// server-authoritative run story for the native graph/replay surface.
    pub const READ_COMPANY_WORKFLOWS: &str = "ReadCompanyWorkflows";
    /// Push revisioned workflow replacements. Each item carries `revision`
    /// and `baseRevision`; consumers replace from snapshot after any gap.
    pub const WATCH_COMPANY_WORKFLOWS: &str = "WatchCompanyWorkflows";
    /// Submit an approve/reject decision to the exact Company OS workflow
    /// approval route, then return a freshly projected workflow dashboard.
    pub const DECIDE_COMPANY_WORKFLOW_APPROVAL: &str = "DecideCompanyWorkflowApproval";
    /// Adjust one workforce agent through the governed Company OS PATCH route
    /// (owner/admin authority enforced server-side; a `company_agent_updated`
    /// receipt is recorded in the same transaction). Returns the fresh
    /// roster projection for that agent.
    pub const PATCH_COMPANY_AGENT: &str = "PatchCompanyAgent";
    /// Generate a reviewable instruction draft without executing tools or saving changes.
    pub const PROPOSE_COMPANY_AGENT_CHANGE: &str = "ProposeCompanyAgentChange";
    pub const READ_COMPANY_AGENT_BUILDER: &str = "ReadCompanyAgentBuilder";
    pub const SAVE_COMPANY_AGENT_BUILDER_DRAFT: &str = "SaveCompanyAgentBuilderDraft";
    pub const CHAT_COMPANY_AGENT_BUILDER: &str = "ChatCompanyAgentBuilder";
    pub const PREVIEW_COMPANY_AGENT_BUILDER: &str = "PreviewCompanyAgentBuilder";
    pub const APPLY_COMPANY_AGENT_BUILDER: &str = "ApplyCompanyAgentBuilder";
    /// Replace one agent's governed skill refs without exposing or replacing
    /// the rest of its adapter configuration.
    pub const PATCH_COMPANY_AGENT_SKILLS: &str = "PatchCompanyAgentSkills";
    /// Create one workforce agent through the governed Company OS POST route
    /// (owner/admin enforced server-side; `company_agent_created` receipt in
    /// the same transaction). Returns the new agent's roster projection.
    pub const CREATE_COMPANY_AGENT: &str = "CreateCompanyAgent";
    /// Delete one workforce agent through the governed Company OS DELETE
    /// route (owner/admin enforced; the last active owner/admin is refused;
    /// `company_agent_deleted` receipt in the same transaction).
    pub const DELETE_COMPANY_AGENT: &str = "DeleteCompanyAgent";
    /// Read the selected company’s current shared entries, never agent-private notes.
    pub const READ_COMPANY_SHARED_MEMORY: &str = "ReadCompanySharedMemory";
    /// Submit an explicit body correction through the company memory review route.
    pub const CORRECT_COMPANY_SHARED_MEMORY: &str = "CorrectCompanySharedMemory";
    /// Read the bounded native memory watchdog projection.
    pub const READ_MEMORY_HEALTH: &str = "ReadMemoryHealth";
    pub const VOICE_CAPABILITIES_V2: &str = "VoiceCapabilitiesV2";
    pub const PREPARE_VOICE_V2: &str = "PrepareVoiceV2";
    pub const OWN_VOICE_V2: &str = "OwnVoiceV2";
    pub const NEGOTIATE_VOICE_V2: &str = "NegotiateVoiceV2";
    pub const CONFIRM_VOICE_MEDIA_V2: &str = "ConfirmVoiceMediaV2";
    pub const REPORT_VOICE_MEDIA_V2: &str = "ReportVoiceMediaV2";
    pub const STOP_VOICE_V2: &str = "StopVoiceV2";
    pub const CANCEL_VOICE_ATTEMPT_V2: &str = "CancelVoiceAttemptV2";
    pub const WATCH_PREVIEWS: &str = "WatchPreviews";
    pub const LIST_HARNESSES: &str = "ListHarnesses";
    pub const CANCEL_INSTALL: &str = "CancelInstall";
    pub const INSTALL_HARNESS: &str = "InstallHarness";
    /// Flip a harness's enablement on the target device (Settings → Providers);
    /// replies with the device's fresh `ListHarnesses` catalog.
    pub const GET_TITLE_SETTINGS: &str = "GetTitleSettings";
    pub const SET_TITLE_SETTINGS: &str = "SetTitleSettings";
    pub const SET_HARNESS_ENABLED: &str = "SetHarnessEnabled";
    pub const LIST_MODELS: &str = "ListModels";
    pub const LIST_SKILLS: &str = "ListSkills";
    pub const LIST_COMMANDS: &str = "ListCommands";
    pub const QUEUE_COMMAND: &str = "QueueCommand";
    pub const TAKE_PROJECT_ACTION_SETUP: &str = "TakeProjectActionSetup";
    /// Pending chat messages issued by this desktop. These are the editable
    /// composer queue, distinct from a harness's slash-command catalog.
    pub const LIST_PENDING_CHAT_COMMANDS: &str = "ListPendingChatCommands";
    /// Cancel one still-pending chat command issued by this desktop.
    pub const CANCEL_PENDING_CHAT_COMMAND: &str = "CancelPendingChatCommand";
    /// Replace this desktop's pending message rows in one authoritative order.
    pub const REORDER_PENDING_CHAT_COMMANDS: &str = "ReorderPendingChatCommands";
    /// Peer-to-peer delivery fallback: the SENDER's engine forwards a queued
    /// command entry (client-minted id and all) straight over the device-room
    /// link when its chat2 rows can't reach the edge but the host's peer link
    /// is alive. The host claims the id in its processed ledger before
    /// executing, so the doc row arriving later dedupes to a no-op —
    /// exactly-once by construction. Params `{chatId, entry}`.
    pub const RELAY_COMMAND: &str = "RelayCommand";
    /// User-driven delivery retry for a chat with unadopted queued sends:
    /// fresh chat2 socket, host nudge, drain pass, and a new delivery escort
    /// per pending command. Params `{chatId}`; IPC-only.
    pub const RETRY_DELIVERY: &str = "RetryDelivery";
    pub const FORK_SIDE_CHAT: &str = "ForkSideChat";
    pub const WATCH_DOC_MESSAGES: &str = "WatchDocMessages";
    /// Explicit user navigation, `{chatId}`. Prioritizes this device's sync
    /// connection; automatic subscriptions and retries must not call it.
    pub const FOCUS_CHAT: &str = "FocusChat";
    /// Messages typed while the agent was busy, held on the chat doc so every
    /// device sees the same queue. `{ chatId }` → `{ items: QueuedMessage[] }`.
    pub const WATCH_QUEUE: &str = "WatchQueue";
    /// Append to the queue. `{ chatId, text, attachments?, holdForTurnEnd? }` → `{ id }`.
    pub const QUEUE_MESSAGE: &str = "QueueMessage";
    /// Retype a queued message; empty text deletes it.
    /// `{ chatId, id, text }` → `{ changed }`.
    pub const UPDATE_QUEUED_MESSAGE: &str = "UpdateQueuedMessage";
    /// Acquire a host-authoritative edit lease for one queued row.
    pub const BEGIN_QUEUED_MESSAGE_EDIT: &str = "BeginQueuedMessageEdit";
    /// Renew an acquired queue edit lease.
    pub const RENEW_QUEUED_MESSAGE_EDIT: &str = "RenewQueuedMessageEdit";
    /// Commit, cancel, discard, or explicitly release an acquired edit.
    pub const FINISH_QUEUED_MESSAGE_EDIT: &str = "FinishQueuedMessageEdit";
    /// Reorder. `{ chatId, id, toIndex }` → `{ changed }`.
    pub const MOVE_QUEUED_MESSAGE: &str = "MoveQueuedMessage";
    pub const REMOVE_QUEUED_MESSAGE: &str = "RemoveQueuedMessage";
    /// Interrupt whatever is running and send this one. `{ chatId, id }` → `{ sent }`.
    pub const SEND_QUEUED_MESSAGE_NOW: &str = "SendQueuedMessageNow";
    /// Steer this row into the live turn without interrupting it.
    /// `{ chatId, id }` → `{ sent }`.
    pub const STEER_QUEUED_MESSAGE_NOW: &str = "SteerQueuedMessageNow";
    /// Nudge every open room client to verify liveness NOW (window focus,
    /// app foregrounded). No params; IPC-only. Each room ignores the hint
    /// unless it has been broadcast-quiet ≥30s, so this is cheap to spam.
    pub const PROBE_SYNC: &str = "ProbeSync";
    /// Live sync introspection (`zeron sync` / debug surfaces): per-room
    /// connection state, last pushed-frame/ack ages, rejoin/probe/resync
    /// counters for the workspace room and every open chat doc. No params;
    /// IPC-only.
    pub const SYNC_STATUS: &str = "SyncStatus";
    /// Pushed edge-connectivity posture (`zeron_proto::Connectivity`):
    /// current value first, then every change — the connection pill /
    /// composer-honesty / queued-badge feed. No params; IPC-only.
    pub const WATCH_CONNECTIVITY: &str = "WatchConnectivity";
    /// In-flight queued-attachment transfers (`zeron_proto::TransferProgress`
    /// list): current set first, then a fresh snapshot per landed chunk —
    /// the sending thumbnail's percent-ring feed. No params; IPC-only.
    pub const WATCH_TRANSFERS: &str = "WatchTransfers";
    pub const WATCH_CHATS: &str = "WatchChats";
    pub const WATCH_SIDEBAR_PREFERENCES: &str = "WatchSidebarPreferences";
    pub const WATCH_DEVICES: &str = "WatchDevices";
    pub const WATCH_SESSIONS: &str = "WatchSessions";
    /// Spaces registry (device+folder pairs) from the workspace doc.
    pub const WATCH_SPACES: &str = "WatchSpaces";
    /// Entity mutations against the workspace doc (feature-inventory §2 DataRpc).
    /// Params are tagged `{op: createChat|createSpace|renameSpace|deleteSpace|
    /// renameChat|setChatArchived|deleteChat|renameDevice|markChatSeen, …}`.
    pub const MUTATE: &str = "Mutate";
    /// This engine's identity → `{deviceId}` (IPC-only; never relay-forwarded —
    /// the answer is about whichever engine you are directly connected to).
    pub const LOCAL_DEVICE: &str = "LocalDevice";
    /// This engine runtime's fixed device and workspace identity.
    pub const ENGINE_INFO: &str = "EngineInfo";
    /// Readiness barrier for the engine runtime. The call completes once stores
    /// and journals are assembled, or fails with the assembly error.
    pub const ENGINE_READY: &str = "EngineReady";
    /// Ask a headless IPC owner to drain its runtime and exit successfully.
    /// Headed IPC owners do not implement this method: closing another app's
    /// engine behind its windows would leave that process unusable.
    pub const STOP_ENGINE: &str = "StopEngine";
    pub const AUTH_STATUS: &str = "AuthStatus";
    // AuthRpc mutations (feature-inventory §2 AuthRpc; IPC-only).
    pub const SIGN_IN: &str = "SignIn";
    pub const SIGN_IN_HEADLESS: &str = "SignInHeadless";
    pub const COMPLETE_SIGN_IN: &str = "CompleteSignIn";
    pub const SIGN_OUT: &str = "SignOut";
    pub const LIST_ORGS: &str = "ListOrgs";
    pub const CREATE_ORG: &str = "CreateOrg";
    pub const SELECT_ORG: &str = "SelectOrg";
    /// One-time local→synced profile import: what's importable (unary).
    pub const LOCAL_IMPORT_STATUS: &str = "LocalImportStatus";
    /// One-time local→synced profile import: run it (stream of progress items).
    pub const IMPORT_LOCAL_WORKSPACE: &str = "ImportLocalWorkspace";
    // Repos / worktrees / folders (ControlRpc, relay-forwardable).
    pub const LIST_REPOS: &str = "ListRepos";
    pub const ADD_REPO: &str = "AddRepo";
    pub const CLONE_REPO: &str = "CloneRepo";
    pub const CREATE_REPO: &str = "CreateRepo";
    pub const LIST_BRANCHES: &str = "ListBranches";
    pub const LIST_REFS: &str = "ListRefs";
    pub const LIST_GIT_HISTORY: &str = "ListGitHistory";
    /// Fuzzy commit-subject / SHA search over the complete public history.
    pub const SEARCH_GIT_HISTORY: &str = "SearchGitHistory";
    /// Resolve hosted profile images for a page of Git commit authors.
    pub const RESOLVE_GIT_AVATARS: &str = "ResolveGitAvatars";
    /// Update remote-tracking refs without changing HEAD, the index, or files.
    pub const FETCH_ALL: &str = "FetchAll";
    pub const SWITCH_REF: &str = "SwitchRef";
    pub const LIST_FOLDERS: &str = "ListFolders";
    /// The device's browse roots: home plus mounted drives/volumes.
    pub const LIST_DRIVES: &str = "ListDrives";
    /// Folders under the host's home by name (new-project picker).
    pub const SEARCH_HOME_FOLDERS: &str = "SearchHomeFolders";
    /// The new-project picker closed: drop the host's home index if unpinned.
    pub const RELEASE_HOME_FOLDER_SEARCH: &str = "ReleaseHomeFolderSearch";
    /// Fuzzy relative-path search rooted in a known chat or space checkout.
    pub const SEARCH_FILES: &str = "SearchFiles";
    // Device-local workspace filesystem operations. All are relay-forwardable;
    // WatchWorkspaceFiles is the only streaming method in this group.
    pub const LIST_WORKSPACE_DIRECTORY: &str = "ListWorkspaceDirectory";
    pub const SEARCH_WORKSPACE_FILES: &str = "SearchWorkspaceFiles";
    /// Start or keep alive a workspace's search index (fire-and-forget warm).
    pub const WARM_WORKSPACE_SEARCH: &str = "WarmWorkspaceSearch";
    /// Plain-text search over a workspace's file contents.
    pub const SEARCH_WORKSPACE_CONTENT: &str = "SearchWorkspaceContent";
    pub const READ_WORKSPACE_IMAGE: &str = "ReadWorkspaceImage";
    pub const READ_WORKSPACE_FILE: &str = "ReadWorkspaceFile";
    pub const MOVE_WORKSPACE_ENTRY: &str = "MoveWorkspaceEntry";
    pub const DELETE_WORKSPACE_ENTRY: &str = "DeleteWorkspaceEntry";
    pub const WRITE_WORKSPACE_FILE: &str = "WriteWorkspaceFile";
    pub const WATCH_WORKSPACE_FILES: &str = "WatchWorkspaceFiles";
    pub const CREATE_WORKTREE: &str = "CreateWorktree";
    pub const DELETE_WORKTREE: &str = "DeleteWorktree";
    // Project Actions are private state on the device that owns the project.
    pub const LIST_PROJECT_ACTIONS: &str = "ListProjectActions";
    pub const UPSERT_PROJECT_ACTION: &str = "UpsertProjectAction";
    pub const DELETE_PROJECT_ACTION: &str = "DeleteProjectAction";
    pub const RUN_PROJECT_ACTION: &str = "RunProjectAction";
    // Terminals (ControlRpc, relay-forwardable; SubscribeTerminal streams).
    pub const OPEN_TERMINAL: &str = "OpenTerminal";
    pub const SUBSCRIBE_TERMINAL: &str = "SubscribeTerminal";
    pub const WRITE_TERMINAL: &str = "WriteTerminal";
    pub const RESIZE_TERMINAL: &str = "ResizeTerminal";
    pub const CLOSE_TERMINAL: &str = "CloseTerminal";
    /// Checkout-diff stream for the target device's chats (DataRpc,
    /// relay-forwardable — diffs are produced where the checkout lives).
    pub const WATCH_CHECKOUT_DIFFS: &str = "WatchCheckoutDiffs";
    pub const WATCH_WORKSPACE_GIT_STATUS: &str = "WatchWorkspaceGitStatus";
    /// Current pull request for one checkout, resolved on the checkout's host device.
    pub const WATCH_CHECKOUT_CHANGE_REQUEST: &str = "WatchCheckoutChangeRequest";
    /// One page of a repository's open pull requests (`filter`, `after`
    /// cursor), with the total count.
    pub const LIST_CHANGE_REQUEST_PAGE: &str = "ListChangeRequestPage";
    /// Resolve a selected checkout through local Git metadata only.
    pub const GET_CHANGE_REQUEST_REPOSITORY: &str = "GetChangeRequestRepository";
    pub const GET_CHANGE_REQUEST: &str = "GetChangeRequest";
    pub const POST_CHANGE_REQUEST_COMMENT: &str = "PostChangeRequestComment";
    pub const GET_CHANGE_REQUEST_DIFF: &str = "GetChangeRequestDiff";
    pub const GET_CHECKOUT_DIFF: &str = "GetCheckoutDiff";
    /// Permanently restore one chat-owned checkout to its current HEAD and
    /// remove only its untracked, non-ignored paths.
    pub const DISCARD_WORKING_TREE: &str = "DiscardWorkingTree";
    pub const GET_CHECKOUT_FILE_DIFF_TEXT: &str = "GetCheckoutFileDiffText";
    // Agent accounts (ControlRpc, relay-forwardable — CLI logins are per-device).
    pub const LIST_AGENT_ACCOUNTS: &str = "ListAgentAccounts";
    pub const ACTIVATE_AGENT_ACCOUNT: &str = "ActivateAgentAccount";
    pub const FORGET_AGENT_ACCOUNT: &str = "ForgetAgentAccount";
    pub const START_AGENT_LOGIN: &str = "StartAgentLogin";
    pub const COMPLETE_AGENT_LOGIN: &str = "CompleteAgentLogin";
    pub const POLL_AGENT_LOGIN: &str = "PollAgentLogin";
    pub const CANCEL_AGENT_LOGIN: &str = "CancelAgentLogin";
    // Uploads / attachments (ControlRpc, relay-forwardable — target the chat's host device).
    pub const UPLOAD_CHUNK: &str = "UploadChunk";
    pub const UPLOAD_COMMIT: &str = "UploadCommit";
    pub const READ_ATTACHMENT_CHUNK: &str = "ReadAttachmentChunk";
    /// Lazy full-tool-output fetch from the R2 sidecar by doc-resident ref
    /// (chat2-sync A3). Edge-direct from any device — never relay-forwarded.
    pub const FETCH_TOOL_BLOB: &str = "FetchToolBlob";
    // Updates (ControlRpc, relay-forwardable — a device reports/applies its own
    // binary's update). Stream: current UpdateStatus, then every change.
    pub const UPDATE_STATUS: &str = "UpdateStatus";
    /// Download + apply the newest release on the target device (symlink-managed
    /// installs; the service restart is scheduled after the reply flushes).
    pub const APPLY_UPDATE: &str = "ApplyUpdate";
    // Device plane (docs/management-plane-contract.md §9.2). IPC-only: never
    // relay-forwardable, never accepts policy content or secrets from the renderer.
    pub const GET_DOCTOR_REPORT: &str = "GetDoctorReport";
    pub const REQUEST_REPAIR: &str = "RequestRepair";
    pub const WATCH_DEVICE_HEALTH: &str = "WatchDeviceHealth";
    pub const GET_DEVICE_POLICY: &str = "GetDevicePolicy";
    pub const RESYNC_DEVICE_POLICY: &str = "ResyncDevicePolicy";
    pub const GET_ENROLLMENT: &str = "GetEnrollment";
    pub const WATCH_DEVICE_COMMANDS: &str = "WatchDeviceCommands";
    pub const ACK_DEVICE_COMMAND: &str = "AckDeviceCommand";
    pub const DECIDE_DEVICE_COMMAND: &str = "DecideDeviceCommand";
    pub const GET_TELEMETRY_STATUS: &str = "GetTelemetryStatus";
    pub const SET_TELEMETRY_LOCAL: &str = "SetTelemetryLocal";
    pub const EXPORT_TELEMETRY_QUEUE: &str = "ExportTelemetryQueue";
    pub const DELETE_TELEMETRY_QUEUE: &str = "DeleteTelemetryQueue";
    pub const LIST_HARNESS_GALLERY: &str = "ListHarnessGallery";
    pub const SAVE_HARNESS_ADAPTER: &str = "SaveHarnessAdapter";
    pub const DELETE_HARNESS_ADAPTER: &str = "DeleteHarnessAdapter";
    pub const TEST_HARNESS_ADAPTER: &str = "TestHarnessAdapter";
    pub const GET_INSTALL_INFO: &str = "GetInstallInfo";
    pub const GET_STARTUP_TIMINGS: &str = "GetStartupTimings";
    /// Device-local agent CLI update lifecycle. The stream emits the complete
    /// ordered status list initially and after every transition.
    pub const WATCH_HARNESS_UPDATES: &str = "WatchHarnessUpdates";
    pub const CHECK_HARNESS_UPDATES: &str = "CheckHarnessUpdates";
    pub const APPLY_HARNESS_UPDATE: &str = "ApplyHarnessUpdate";
    pub const CANCEL_HARNESS_UPDATE: &str = "CancelHarnessUpdate";
    pub const DISMISS_HARNESS_UPDATE: &str = "DismissHarnessUpdate";
    pub const SET_HARNESS_UPDATE_POLICY: &str = "SetHarnessUpdatePolicy";
}

/// Minimal identity for the company bound by the host, never a client-selected tenant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyIdentity {
    pub company_id: String,
    pub display_name: String,
}

pub const COMPANY_FIRST_RUN_SCHEMA: &str = "company-os.desktop-first-run.v1";

/// Sanitized first-run evidence. Progress is derived from Company OS records,
/// never renderer-local checkboxes, and no credential crosses this boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyFirstRunProjection {
    pub schema: String,
    pub company_id: Option<String>,
    pub company_name: Option<String>,
    pub principal_active: bool,
    pub model_ready: bool,
    pub proof_run_id: Option<String>,
    pub receipt_id: Option<String>,
    /// Stable recovery category; raw HTTP bodies and secrets are excluded.
    pub issue_code: Option<String>,
}

/// Bounded read-only repository work, independent of Company OS task imports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryBeadsSnapshot {
    pub repository_name: String,
    pub issues: Vec<RepositoryBead>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryBead {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: Option<u8>,
    pub issue_type: String,
    pub assignee: Option<String>,
    pub description: Option<String>,
}

pub const COMPANY_TASK_DETAIL_SCHEMA: &str = "company-os.task-detail.v1";

/// Requesting a task does not allow overriding the host's company binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadCompanyTaskDetailParams {
    pub task_id: String,
}

/// Allowlisted read-only task record shared by the native UI and host adapter.
/// Timestamps are normalized RFC 3339; free text is sanitized and bounded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyTaskDetail {
    pub schema: String,
    pub company_id: String,
    pub task_id: String,
    pub display_number: Option<u32>,
    pub title: String,
    pub specification: Option<String>,
    pub specification_truncated: bool,
    pub owner: Option<String>,
    pub state: String,
    pub requires_human: bool,
    pub due_at: Option<String>,
    pub run: Option<CompanyTaskRunSummary>,
}

/// A run snapshot describes execution status; it is not a quality verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyTaskRunSummary {
    pub run_id: Option<String>,
    pub status: String,
    pub updated_at: Option<String>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedMemoryEntry {
    pub id: String,
    pub title: String,
    pub body: String,
    pub updated_at: String,
    pub source: String,
    pub author: Option<String>,
    pub verified: bool,
    pub editable: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedMemorySnapshot {
    pub company_id: String,
    pub entries: Vec<SharedMemoryEntry>,
}

/// Versioned, evidence-only projection for the desktop Lessons surface.
/// A pattern means the same human choice recurred across at least two distinct
/// decision episodes. It is not a policy recommendation or a quality verdict.
pub const COMPANY_RECURRING_OVERRIDES_SCHEMA: &str = "company-os.recurring-overrides.v1";
pub const COMPANY_RECURRING_OVERRIDES_ACCESS_DENIED: &str =
    "company_recurring_overrides_access_denied";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyRecurringOverridesProjection {
    pub schema: String,
    pub company_id: String,
    pub patterns: Vec<CompanyRecurringOverridePattern>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyRecurringOverridePattern {
    pub id: String,
    pub decision_key: String,
    pub recommended_option: String,
    pub selected_option: String,
    pub count: usize,
    pub mature_outcome_episode_count: usize,
    pub occurrences: Vec<CompanyRecurringOverrideOccurrence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyRecurringOverrideOccurrence {
    pub episode_id: String,
    pub question: String,
    pub opened_at: String,
    pub reason: String,
    pub has_mature_outcome_evidence: bool,
}

/// Stable capability error codes transported without provider stderr.
pub mod capability_errors {
    pub const PULL_REQUESTS_CLI_UNAVAILABLE: &str = "pull_requests.cli_unavailable";
    pub const PULL_REQUESTS_AUTHENTICATION: &str = "pull_requests.authentication";
    pub const PULL_REQUESTS_RATE_LIMITED: &str = "pull_requests.rate_limited";
    pub const PULL_REQUESTS_TIMEOUT: &str = "pull_requests.timeout";
    pub const PULL_REQUESTS_DECODE: &str = "pull_requests.decode";
    pub const PULL_REQUESTS_COMMAND_FAILED: &str = "pull_requests.command_failed";
}

#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("bad params: {0}")]
    BadParams(String),
    /// Stable machine-readable capability failure preserved across transports.
    #[error("capability error: {0}")]
    Capability(String),
    #[error("{0}")]
    Failed(String),
    #[error("transport: {0}")]
    Transport(String),
    #[error("connection closed")]
    Closed,
}

/// A client-originated frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientFrame {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub params: serde_json::Value,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel: bool,
}

/// A server-originated frame. Exactly one of `ok` / `err` / `item` / `done` is meaningful.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerFrame {
    pub id: u64,
    /// `"ok": null` is a reply whose value is `null` (for example an absent
    /// `Option`), distinct from a frame without `ok`.
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub ok: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

fn present_value<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// What a service returns for one invocation.
pub enum RpcReply {
    /// Unary response — sent as `{id, ok}`.
    Value(serde_json::Value),
    /// Stream — each item sent as `{id, item}`, then `{id, done: true}` when it ends.
    Stream(BoxStream<'static, serde_json::Value>),
}

impl RpcReply {
    /// Serialize a value into a unary reply.
    pub fn value<T: Serialize>(value: &T) -> Result<Self, RpcError> {
        serde_json::to_value(value)
            .map(RpcReply::Value)
            .map_err(|e| RpcError::Failed(format!("serialize response: {e}")))
    }
}

/// Server-side dispatch: one implementation serves every transport.
#[async_trait]
pub trait RpcService: Send + Sync + 'static {
    async fn handle(&self, method: &str, params: serde_json::Value) -> Result<RpcReply, RpcError>;
}

/// Deserialize typed params out of the envelope's `params` value.
pub fn parse_params<T: serde::de::DeserializeOwned>(
    params: serde_json::Value,
) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|e| RpcError::BadParams(e.to_string()))
}

/// Spawn an in-memory server for `service` and return a connected client.
/// Same envelopes, same dispatch loop as the WebSocket path — the in-process UI
/// transport (ARCHITECTURE §1 "zero serialization shortcuts").
pub fn memory_client(service: Arc<dyn RpcService>) -> RpcClient {
    let (client_out, server_in) = tokio::sync::mpsc::channel::<String>(256);
    let (server_out, client_in) = tokio::sync::mpsc::channel::<String>(256);
    tokio::spawn(serve_connection(service, server_out, server_in));
    RpcClient::new(client_out, client_in)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::sync::Mutex;

    struct TestService;

    #[test]
    fn company_surface_rpc_method_names_are_stable() {
        assert_eq!(methods::READ_COMPANY_AGENTS, "ReadCompanyAgents");
        assert_eq!(
            methods::READ_COMPANY_WORKSPACE_FILE,
            "ReadCompanyWorkspaceFile"
        );
        assert_eq!(
            methods::WRITE_COMPANY_WORKSPACE_FILE,
            "WriteCompanyWorkspaceFile"
        );
        assert_eq!(methods::READ_COMPANY_SKILLS, "ReadCompanySkills");
        assert_eq!(methods::READ_COMPANY_CONNECTORS, "ReadCompanyConnectors");
        assert_eq!(methods::QUERY_COMPANY_TRACES, "QueryCompanyTraces");
        assert_eq!(methods::WATCH_COMPANY_TRACES, "WatchCompanyTraces");
        assert_eq!(methods::LIST_WORKSPACE_FILES, "ListWorkspaceFiles");
        assert_eq!(methods::READ_COMPANY_RUN_STORY, "ReadCompanyRunStory");
        assert_eq!(methods::READ_COMPANY_RUN_TIMELINE, "ReadCompanyRunTimeline");
        assert_eq!(methods::READ_COMPANY_RUN_DIFF, "ReadCompanyRunDiff");
        assert_eq!(
            methods::PREVIEW_COMPANY_RUN_OPERATION,
            "PreviewCompanyRunOperation"
        );
        assert_eq!(
            methods::READ_COMPANY_RECURRING_OVERRIDES,
            "ReadCompanyRecurringOverrides"
        );
        assert_eq!(
            methods::GET_COMPANY_EXECUTOR_CONNECT_URL,
            "GetCompanyExecutorConnectUrl"
        );
        assert_eq!(
            methods::READ_COMPANY_EXECUTOR_CONNECTIONS,
            "ReadCompanyExecutorConnections"
        );
        assert_eq!(
            methods::SYNC_COMPANY_EXECUTOR_CONNECTOR,
            "SyncCompanyExecutorConnector"
        );
        assert_eq!(methods::READ_COMPANY_MCP_REGISTRY, "ReadCompanyMcpRegistry");
        assert_eq!(methods::ADD_COMPANY_CONNECTOR, "AddCompanyConnector");
        assert_eq!(
            methods::DISCOVER_COMPANY_MCP_TOOLS,
            "DiscoverCompanyMcpTools"
        );
        assert_eq!(methods::PROMOTE_COMPANY_MCP_TOOL, "PromoteCompanyMcpTool");
        assert_eq!(
            methods::SEARCH_COMPANY_MCP_DIRECTORY,
            "SearchCompanyMcpDirectory"
        );
        assert_eq!(
            methods::INSTALL_COMPANY_MCP_CONNECTOR,
            "InstallCompanyMcpConnector"
        );
        assert_eq!(
            methods::TRUST_COMPANY_MCP_CONNECTOR,
            "TrustCompanyMcpConnector"
        );
        assert_eq!(
            methods::AUTHENTICATE_COMPANY_MCP_CONNECTOR,
            "AuthenticateCompanyMcpConnector"
        );
        assert_eq!(
            methods::CONNECT_COMPANY_MCP_CONNECTOR,
            "ConnectCompanyMcpConnector"
        );
        assert_eq!(methods::READ_COMPANY_WORKFLOWS, "ReadCompanyWorkflows");
        assert_eq!(methods::WATCH_COMPANY_WORKFLOWS, "WatchCompanyWorkflows");
        assert_eq!(
            methods::DECIDE_COMPANY_WORKFLOW_APPROVAL,
            "DecideCompanyWorkflowApproval"
        );
    }

    #[test]
    fn company_extension_rpc_method_names_are_stable() {
        assert_eq!(methods::ADMIT_COMPANY_EXTENSION, "AdmitCompanyExtension");
        assert_eq!(
            methods::INSPECT_COMPANY_EXTENSION,
            "InspectCompanyExtension"
        );
        assert_eq!(
            methods::LIST_COMPANY_EXTENSION_STORE,
            "ListCompanyExtensionStore"
        );
        assert_eq!(
            methods::GET_COMPANY_EXTENSION_DOCTOR,
            "GetCompanyExtensionDoctor"
        );
        assert_eq!(
            methods::GET_COMPANY_EXTENSION_DEBUG,
            "GetCompanyExtensionDebug"
        );
        assert_eq!(
            methods::SET_COMPANY_EXTENSION_SAFE_MODE,
            "SetCompanyExtensionSafeMode"
        );
        assert_eq!(
            methods::LIST_COMPANY_EXTENSION_MCP,
            "ListCompanyExtensionMcp"
        );
        assert_eq!(
            methods::DECLARE_COMPANY_EXTENSION_MCP,
            "DeclareCompanyExtensionMcp"
        );
        assert_eq!(
            methods::DECLARE_COMPANY_EXTENSION_CONTRIBUTION,
            "DeclareCompanyExtensionContribution"
        );
        assert_eq!(
            methods::LINK_COMPANY_EXTENSION_DEV,
            "LinkCompanyExtensionDev"
        );
        assert_eq!(
            methods::REPORT_COMPANY_EXTENSION_CRASH,
            "ReportCompanyExtensionCrash"
        );
        assert_eq!(methods::ACCEPT_COMPANY_FOLLOW_UP, "AcceptCompanyFollowUp");
        assert_eq!(methods::READ_COMPANY_EVIDENCE, "ReadCompanyEvidence");
    }

    struct CancelAwareService {
        dropped: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(dropped) = self.0.take() {
                let _ = dropped.send(());
            }
        }
    }

    #[async_trait]
    impl RpcService for CancelAwareService {
        async fn handle(
            &self,
            method: &str,
            _params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            if !matches!(
                method,
                methods::WATCH_CHECKOUT_CHANGE_REQUEST | methods::WATCH_HARNESS_UPDATES | "Silent"
            ) {
                return Err(RpcError::UnknownMethod(method.into()));
            }
            let guard = DropSignal(self.dropped.lock().unwrap().take());
            let stream = futures::stream::unfold(guard, |guard| async move {
                let item = std::future::pending::<Option<(serde_json::Value, DropSignal)>>().await;
                drop(guard);
                item
            });
            if method == methods::WATCH_HARNESS_UPDATES {
                // Update watches send an initial status snapshot, then may stay
                // quiet indefinitely. Legacy peers do not send a readiness frame.
                return Ok(RpcReply::Stream(
                    futures::stream::once(async { serde_json::json!([]) })
                        .chain(stream)
                        .boxed(),
                ));
            }
            Ok(RpcReply::Stream(stream.boxed()))
        }
    }

    #[async_trait]
    impl RpcService for TestService {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                "Echo" => Ok(RpcReply::Value(params)),
                "Count" => {
                    let n = params.get("n").and_then(|v| v.as_u64()).unwrap_or(0);
                    Ok(RpcReply::Stream(
                        futures::stream::iter((0..n).map(|i| serde_json::json!(i))).boxed(),
                    ))
                }
                "Never" => Ok(RpcReply::Stream(futures::stream::pending().boxed())),
                "Boom" => Err(RpcError::Failed("boom".into())),
                "Capability" => Err(RpcError::Capability(
                    capability_errors::PULL_REQUESTS_AUTHENTICATION.into(),
                )),
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    #[tokio::test]
    async fn memory_call_stream_and_error() {
        let client = memory_client(Arc::new(TestService));

        let echoed = client
            .call("Echo", serde_json::json!({"x": 1}))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!({"x": 1}));

        let mut items = client
            .subscribe("Count", serde_json::json!({"n": 3}))
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Some(v) = items.recv().await {
            seen.push(v);
        }
        assert_eq!(
            seen,
            vec![
                serde_json::json!(0),
                serde_json::json!(1),
                serde_json::json!(2)
            ]
        );

        let err = client
            .call("Boom", serde_json::Value::Null)
            .await
            .unwrap_err();
        assert!(matches!(err, RpcError::Failed(m) if m == "boom"));

        let err = client
            .call("Capability", serde_json::Value::Null)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            RpcError::Capability(code)
                if code == capability_errors::PULL_REQUESTS_AUTHENTICATION
        ));
    }

    #[tokio::test]
    async fn checked_stream_acknowledges_support_and_preserves_unknown_method() {
        let client = memory_client(Arc::new(TestService));

        let mut items = client
            .subscribe_checked("Count", serde_json::json!({"n": 1}))
            .await
            .unwrap();
        assert_eq!(items.recv().await, Some(serde_json::json!(0)));
        assert_eq!(items.recv().await, None);

        let error = match client
            .subscribe_checked("FutureStream", serde_json::Value::Null)
            .await
        {
            Ok(_) => panic!("old service must reject unknown stream"),
            Err(error) => error,
        };
        assert!(matches!(error, RpcError::UnknownMethod(method) if method == "FutureStream"));
    }

    #[tokio::test]
    async fn dropping_checked_subscription_cancels_pending_server_stream() {
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let client = memory_client(Arc::new(CancelAwareService {
            dropped: Mutex::new(Some(dropped_tx)),
        }));
        let stream = client
            .subscribe_checked(
                methods::WATCH_CHECKOUT_CHANGE_REQUEST,
                serde_json::Value::Null,
            )
            .await
            .unwrap();

        drop(stream);

        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .expect("server stream cancelled")
            .expect("drop signal");
    }

    #[tokio::test]
    async fn scoped_subscription_returns_before_first_item_and_cancels_silence() {
        let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
        let service = Arc::new(CancelAwareService {
            dropped: Mutex::new(Some(dropped_tx)),
        });
        let client = memory_client(service.clone());
        let stream = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.subscribe_scoped("Silent", serde_json::Value::Null),
        )
        .await
        .unwrap()
        .unwrap();
        while service.dropped.lock().unwrap().is_some() {
            tokio::task::yield_now().await;
        }
        drop(stream);
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn dropping_one_device_update_watch_preserves_the_other() {
        let (first_tx, first_rx) = tokio::sync::oneshot::channel();
        let (second_tx, mut second_rx) = tokio::sync::oneshot::channel();
        let first = memory_client(Arc::new(CancelAwareService {
            dropped: Mutex::new(Some(first_tx)),
        }));
        let second = memory_client(Arc::new(CancelAwareService {
            dropped: Mutex::new(Some(second_tx)),
        }));
        let first_watch = first
            .subscribe_checked(methods::WATCH_HARNESS_UPDATES, serde_json::Value::Null)
            .await
            .unwrap();
        let second_watch = second
            .subscribe_checked(methods::WATCH_HARNESS_UPDATES, serde_json::Value::Null)
            .await
            .unwrap();

        drop(first_watch);
        tokio::time::timeout(std::time::Duration::from_secs(1), first_rx)
            .await
            .expect("first device's quiet stream cancelled")
            .expect("first drop signal");
        assert!(matches!(
            second_rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        drop(second_watch);
        tokio::time::timeout(std::time::Duration::from_secs(1), second_rx)
            .await
            .expect("second device's quiet stream cancelled")
            .expect("second drop signal");
    }

    #[tokio::test]
    async fn unary_null_reply_resolves_the_call() {
        let client = memory_client(Arc::new(TestService));
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.call("Echo", serde_json::Value::Null),
        )
        .await
        .expect("a null reply is a reply")
        .unwrap();
        assert_eq!(reply, serde_json::Value::Null);
        let frame: ServerFrame = serde_json::from_str(r#"{"id":1,"ok":null}"#).unwrap();
        assert_eq!(frame.ok, Some(serde_json::Value::Null));
        let frame: ServerFrame = serde_json::from_str(r#"{"id":1,"done":true}"#).unwrap();
        assert_eq!(frame.ok, None);
    }

    #[tokio::test]
    async fn websocket_round_trip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // The loopback listener fails closed (§9.1): serve with a token the
        // way `serve_ipc` does and dial with the file's value.
        let dir = tempfile::tempdir().unwrap();
        let token = auth::write_token(dir.path()).unwrap();
        let value = token.as_str().to_string();
        tokio::spawn(serve_ws_listener_with_token(
            listener,
            Arc::new(TestService),
            token.into_shared(),
        ));

        let client = connect_ws_with_token(&format!("ws://127.0.0.1:{port}"), &value)
            .await
            .unwrap();
        let echoed = client
            .call("Echo", serde_json::json!("hello"))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!("hello"));

        let mut items = client
            .subscribe("Count", serde_json::json!({"n": 2}))
            .await
            .unwrap();
        assert_eq!(items.recv().await, Some(serde_json::json!(0)));
        assert_eq!(items.recv().await, Some(serde_json::json!(1)));
        assert_eq!(items.recv().await, None);
    }

    #[tokio::test]
    async fn handshake_with_origin_header_is_rejected() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let token = auth::write_token(dir.path()).unwrap();
        let value = token.as_str().to_string();
        tokio::spawn(serve_ws_listener_with_token(
            listener,
            Arc::new(TestService),
            token.into_shared(),
        ));

        // A browser page opening ws://127.0.0.1:{port} always sends Origin;
        // the server must refuse the handshake before serving any RPC.
        let mut req = format!("ws://127.0.0.1:{port}")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("origin", "https://evil.example".parse().unwrap());
        let result = tokio_tungstenite::connect_async(req).await;
        assert!(
            result.is_err(),
            "handshake carrying an Origin header must be rejected"
        );

        // A native viewport (no Origin, right token) still connects and can
        // call RPC — the reject must not be a blanket denial.
        let client = connect_ws_with_token(&format!("ws://127.0.0.1:{port}"), &value)
            .await
            .unwrap();
        let echoed = client.call("Echo", serde_json::json!("ok")).await.unwrap();
        assert_eq!(echoed, serde_json::json!("ok"));
    }

    #[tokio::test]
    async fn dropping_stream_receiver_cancels_server_side() {
        let client = memory_client(Arc::new(TestService));
        let items = client
            .subscribe("Never", serde_json::Value::Null)
            .await
            .unwrap();
        drop(items);
        // The next unary call still works — the dead stream didn't wedge the connection.
        let echoed = client.call("Echo", serde_json::json!(2)).await.unwrap();
        assert_eq!(echoed, serde_json::json!(2));
    }
}
