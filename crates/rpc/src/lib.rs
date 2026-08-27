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

mod client;
pub mod device_room;
mod server;

pub use client::{RpcClient, connect_ws};
pub use device_room::{
    DeviceFrameHeader, DeviceLink, HostRelay, HostRelayConfig, LinkCache, LinkCacheConfig,
    NudgeHandler, StaticToken, TokenSource, decode_device_frame, device_room_ws_url,
    encode_device_frame,
};
pub use server::{serve_connection, serve_ws_listener};

/// RPC method names — single source of truth for both ends.
/// Full surface: docs/research/feature-inventory.md §2.
pub mod methods {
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
    /// Read the bounded, sanitized activity projection for one chat/run.
    pub const READ_COMPANY_ACTIVITY: &str = "ReadCompanyActivity";
    /// Stream sanitized activity rows; raw inputs and reasoning never cross.
    pub const WATCH_COMPANY_ACTIVITY: &str = "WatchCompanyActivity";
    /// Read one Company OS workspace file through the authenticated broker.
    pub const READ_WORKSPACE_FILE: &str = "ReadWorkspaceFile";
    /// Read one bounded, digest-verified Company OS evidence artifact.
    pub const READ_COMPANY_EVIDENCE: &str = "ReadCompanyEvidence";
    /// Write a workspace file through Company OS authority and return a receipt.
    pub const WRITE_WORKSPACE_FILE: &str = "WriteWorkspaceFile";
    /// Accept an advisory follow-up through Company OS' task/action route.
    pub const ACCEPT_COMPANY_FOLLOW_UP: &str = "AcceptCompanyFollowUp";
    /// Read the sanitized Company OS workforce roster (`company_agents`).
    /// Read-only projection: adapter configs never cross.
    pub const READ_COMPANY_AGENTS: &str = "ReadCompanyAgents";
    /// Read the imported, secret-free Company OS skill catalog.
    pub const READ_COMPANY_SKILLS: &str = "ReadCompanySkills";
    /// Read connector templates and redacted linked-account identities.
    pub const READ_COMPANY_CONNECTORS: &str = "ReadCompanyConnectors";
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
    /// Read the bounded native memory watchdog projection.
    pub const READ_MEMORY_HEALTH: &str = "ReadMemoryHealth";
    pub const LIST_HARNESSES: &str = "ListHarnesses";
    /// Flip a harness's enablement on the target device (Settings → Agents);
    /// replies with the device's fresh `ListHarnesses` catalog.
    pub const SET_HARNESS_ENABLED: &str = "SetHarnessEnabled";
    pub const LIST_MODELS: &str = "ListModels";
    pub const LIST_COMMANDS: &str = "ListCommands";
    pub const QUEUE_COMMAND: &str = "QueueCommand";
    pub const WATCH_DOC_MESSAGES: &str = "WatchDocMessages";
    /// Nudge every open room client to verify liveness NOW (window focus,
    /// app foregrounded). No params; IPC-only. Each room ignores the hint
    /// unless it has been broadcast-quiet ≥30s, so this is cheap to spam.
    pub const PROBE_SYNC: &str = "ProbeSync";
    /// Live sync introspection (`zeron sync` / debug surfaces): per-room
    /// connection state, last pushed-frame/ack ages, rejoin/probe/resync
    /// counters for the workspace room and every open chat doc. No params;
    /// IPC-only.
    pub const SYNC_STATUS: &str = "SyncStatus";
    pub const WATCH_CHATS: &str = "WatchChats";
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
    /// Update remote-tracking refs without changing HEAD, the index, or files.
    pub const FETCH_ALL: &str = "FetchAll";
    pub const SWITCH_REF: &str = "SwitchRef";
    pub const LIST_FOLDERS: &str = "ListFolders";
    /// Fuzzy relative-path search rooted in a known chat or space checkout.
    pub const SEARCH_FILES: &str = "SearchFiles";
    pub const CREATE_WORKTREE: &str = "CreateWorktree";
    pub const DELETE_WORKTREE: &str = "DeleteWorktree";
    // Terminals (ControlRpc, relay-forwardable; SubscribeTerminal streams).
    pub const OPEN_TERMINAL: &str = "OpenTerminal";
    pub const SUBSCRIBE_TERMINAL: &str = "SubscribeTerminal";
    pub const WRITE_TERMINAL: &str = "WriteTerminal";
    pub const RESIZE_TERMINAL: &str = "ResizeTerminal";
    pub const CLOSE_TERMINAL: &str = "CloseTerminal";
    /// Checkout-diff stream for the target device's chats (DataRpc,
    /// relay-forwardable — diffs are produced where the checkout lives).
    pub const WATCH_CHECKOUT_DIFFS: &str = "WatchCheckoutDiffs";
    pub const GET_CHECKOUT_DIFF: &str = "GetCheckoutDiff";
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
}

#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("bad params: {0}")]
    BadParams(String),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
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

    struct TestService;

    #[test]
    fn company_surface_rpc_method_names_are_stable() {
        assert_eq!(methods::READ_COMPANY_AGENTS, "ReadCompanyAgents");
        assert_eq!(methods::READ_COMPANY_SKILLS, "ReadCompanySkills");
        assert_eq!(methods::READ_COMPANY_CONNECTORS, "ReadCompanyConnectors");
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
    }

    #[tokio::test]
    async fn websocket_round_trip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_ws_listener(listener, Arc::new(TestService)));

        let client = connect_ws(&format!("ws://127.0.0.1:{port}")).await.unwrap();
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
        tokio::spawn(serve_ws_listener(listener, Arc::new(TestService)));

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

        // A native viewport (no Origin) still connects and can call RPC — the
        // reject must not be a blanket denial.
        let client = connect_ws(&format!("ws://127.0.0.1:{port}")).await.unwrap();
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
