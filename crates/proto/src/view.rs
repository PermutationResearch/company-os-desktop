//! Frontend-agnostic view logic: the derivations every viewport needs and none
//! of them should own — sort orders, staleness gating, sidebar grouping, the
//! boot gate, relative times.
//!
//! This lives in `proto` rather than in the viewport crate so the rules stay
//! pure and independently testable: the same workspace doc must produce the
//! same row order on every surface, and there is exactly one implementation
//! and one test suite per rule.
//!
//! Everything in this module is pure. `chat_indicator` (the status derivation
//! these gate on) is in [`crate::entities`].

use chrono::{DateTime, Utc};

use crate::{AuthState, Chat, ChatIndicator, Session, SessionStatus, Space, WorkspaceScope};

// ---------------------------------------------------------------------------
// Connection + status
// ---------------------------------------------------------------------------

/// Viewport ⇄ engine connection lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Connecting,
    Ready,
    Failed(String),
}

/// What a chat's status dot / working indicator should show right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    None,
    Working,
    AwaitingInput,
    Errored,
}

/// A `Working`/`AwaitingInput` session older than this is treated as dead — a
/// crashed backend must never show an eternal "Working" (feature-inventory
/// §1.12). Engines heartbeat sessions well inside this window.
pub const SESSION_STALE_MS: i64 = 45_000;

/// Staleness-checked indicator for a session row. Pure.
pub fn effective_indicator(session: Option<&Session>, now: DateTime<Utc>) -> Indicator {
    let Some(session) = session else {
        return Indicator::None;
    };
    match session.status {
        SessionStatus::Idle => Indicator::None,
        SessionStatus::Errored => Indicator::Errored,
        SessionStatus::Working | SessionStatus::AwaitingInput => {
            let age_ms = now
                .signed_duration_since(session.updated_at)
                .num_milliseconds();
            if age_ms > SESSION_STALE_MS {
                Indicator::None
            } else if session.status == SessionStatus::Working {
                Indicator::Working
            } else {
                Indicator::AwaitingInput
            }
        }
    }
}

/// Subagents running under a chat, staleness-checked like
/// [`effective_indicator`]: a session row nobody has refreshed inside
/// [`SESSION_STALE_MS`] belongs to a dead engine and counts nothing. Pure.
pub fn running_subagents(session: Option<&Session>, now: DateTime<Utc>) -> u32 {
    session
        .filter(|s| now.signed_duration_since(s.updated_at).num_milliseconds() <= SESSION_STALE_MS)
        .map_or(0, |s| s.running_subagents)
}

/// The full display status for a chat row / tab dot: live states win, then the
/// synced seen marker decides completed-vs-idle. Staleness gating rides on
/// [`effective_indicator`]; the derivation itself is [`crate::chat_indicator`].
pub fn display_status(chat: &Chat, session: Option<&Session>, now: DateTime<Utc>) -> ChatIndicator {
    let live = session.filter(|s| effective_indicator(Some(s), now) != Indicator::None);
    crate::chat_indicator(chat, live)
}

/// Attention bucket for the sidebar's Active list — lower is more urgent.
pub fn attention_rank(status: ChatIndicator) -> u8 {
    match status {
        ChatIndicator::AwaitingInput => 0,
        ChatIndicator::Errored => 1,
        ChatIndicator::Working => 2,
        ChatIndicator::Completed => 3,
        ChatIndicator::Idle => 4,
    }
}

// ---------------------------------------------------------------------------
// Sort orders
// ---------------------------------------------------------------------------

/// Active-list order: pure recency (`last_message_at` desc, `created_at`
/// fallback), id tiebreak so the sort is total. Deliberately NOT
/// attention-bucketed: status drives the DOT, never the position — bucketing
/// meant that merely OPENING a completed session (completed → seen → idle)
/// dropped its row under the pointer (user report: "their position in the
/// scrollbar changes"). Matches the old sidebar, which rendered chats in
/// recency order and let the dots carry urgency; [`attention_rank`] still
/// aggregates the space rows' urgency dot.
pub fn sort_active(rows: &mut Vec<(ChatIndicator, &Chat)>) {
    rows.sort_by(|(_, a), (_, b)| {
        let ka = a.last_message_at.unwrap_or(a.created_at);
        let kb = b.last_message_at.unwrap_or(b.created_at);
        kb.cmp(&ka).then_with(|| a.id.cmp(&b.id))
    });
}

/// Session-tab order for a space: creation order (activity never reorders
/// tabs), id tiebreak. Pure.
pub fn sort_tabs(chats: &mut [&Chat]) {
    chats.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Spaces list order: creation order, id tiebreak — total and stable across
/// devices. Pure.
pub fn sort_spaces(spaces: &mut [Space]) {
    spaces.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// The project a space belongs to: spaces sharing a repository identity —
/// clones and worktrees of one repository, on any device — are one project.
/// A space without an identity is a project of its own. Pure.
pub fn project_key(space: &Space) -> String {
    match space.repository_id.as_deref() {
        Some(repository_id) => format!("repo:{repository_id}"),
        None => space.id.clone(),
    }
}

/// The space that speaks for `space`'s whole project: the oldest member, id
/// tiebreak. Its name and color stand for every member, and the choice is
/// the same on every device, so a repository looks alike everywhere. Pure.
pub fn representative_space<'a>(spaces: &'a [Space], space: &'a Space) -> &'a Space {
    let Some(repository_id) = space.repository_id.as_deref() else {
        return space;
    };
    spaces
        .iter()
        .filter(|s| s.repository_id.as_deref() == Some(repository_id))
        .min_by_key(|s| (s.created_at, s.id.as_str()))
        .unwrap_or(space)
}

/// Sidebar order: `last_message_at` desc, falling back to `created_at`; ties
/// break by `created_at` desc then id so the sort is total and stable across
/// devices. Pure.
pub fn sort_chats(chats: &mut [Chat]) {
    chats.sort_by(|a, b| {
        let ka = a.last_message_at.unwrap_or(a.created_at);
        let kb = b.last_message_at.unwrap_or(b.created_at);
        kb.cmp(&ka)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

// ---------------------------------------------------------------------------
// Boot gate
// ---------------------------------------------------------------------------

/// The app gate (zeron's App.tsx phases). Pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatePhase {
    /// Booting / probing — splash covers this.
    Loading,
    /// Engine unreachable and embedding failed.
    Failed(String),
    /// Engine up, but signed out — show the sign-in card.
    SignIn,
    /// Signed in but no organization selected — "Create your workspace".
    OrgGate,
    /// Render the shell.
    Ready,
}

/// Missing scope is treated as synced. Current engines always publish
/// [`WorkspaceScope`] before becoming ready, while old daemons are deliberately
/// kept behind the account gate instead of being mistaken for local runtimes.
pub fn gate_phase(
    connection: &ConnectionStatus,
    workspace_scope: Option<WorkspaceScope>,
    auth: Option<&AuthState>,
) -> GatePhase {
    match connection {
        ConnectionStatus::Connecting => GatePhase::Loading,
        ConnectionStatus::Failed(err) => GatePhase::Failed(err.clone()),
        ConnectionStatus::Ready => match workspace_scope.unwrap_or(WorkspaceScope::Synced) {
            WorkspaceScope::Local | WorkspaceScope::Development => GatePhase::Ready,
            WorkspaceScope::Synced => match auth {
                Some(AuthState::NeedsOrganization { .. }) => GatePhase::OrgGate,
                Some(AuthState::SignedIn { .. }) => GatePhase::Ready,
                Some(AuthState::SignedOut) | None => GatePhase::SignIn,
            },
        },
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;

    fn space(id: &str, device: &str, repository: Option<&str>, minutes: i64) -> Space {
        Space {
            id: id.into(),
            device_id: device.into(),
            path: format!("/{device}/{id}"),
            name: None,
            git_detected: repository.is_some(),
            git_checked_at: None,
            checkout_id: None,
            repository_id: repository.map(str::to_string),
            created_at: DateTime::<Utc>::UNIX_EPOCH + chrono::TimeDelta::minutes(minutes),
        }
    }

    #[test]
    fn spaces_sharing_a_repository_are_one_project_led_by_the_oldest() {
        let spaces = vec![
            space("laptop", "mac", Some("github.com/o/r"), 2),
            space("server", "vps", Some("github.com/o/r"), 1),
            space("notes", "mac", None, 0),
        ];
        assert_eq!(project_key(&spaces[0]), "repo:github.com/o/r");
        assert_eq!(project_key(&spaces[0]), project_key(&spaces[1]));
        assert_eq!(project_key(&spaces[2]), "notes");
        assert_eq!(representative_space(&spaces, &spaces[0]).id, "server");
        assert_eq!(representative_space(&spaces, &spaces[1]).id, "server");
        assert_eq!(representative_space(&spaces, &spaces[2]).id, "notes");
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;
    use crate::UserProfile;

    fn user() -> UserProfile {
        UserProfile {
            id: "user-1".into(),
            email: "user@example.com".into(),
            name: None,
        }
    }

    fn running_session(running: u32, updated_at: DateTime<Utc>) -> Session {
        Session {
            last_completed_turn: None,
            chat_id: "chat".into(),
            device_id: "dev".into(),
            status: SessionStatus::Working,
            started_at: None,
            updated_at,
            running_subagents: running,
            context_used_tokens: None,
            context_window_tokens: None,
        }
    }

    #[test]
    fn running_subagents_count_only_while_the_session_row_is_fresh() {
        let now = Utc::now();
        let fresh = running_session(3, now - chrono::Duration::seconds(10));
        assert_eq!(running_subagents(Some(&fresh), now), 3);
        // A crashed engine's row must not badge a chat forever.
        let stale = running_session(
            3,
            now - chrono::Duration::milliseconds(SESSION_STALE_MS + 1),
        );
        assert_eq!(running_subagents(Some(&stale), now), 0);
        assert_eq!(running_subagents(None, now), 0);
    }

    #[test]
    fn workspace_scope_controls_the_auth_gate() {
        assert_eq!(
            gate_phase(
                &ConnectionStatus::Ready,
                Some(WorkspaceScope::Local),
                Some(&AuthState::SignedOut),
            ),
            GatePhase::Ready
        );
        assert_eq!(
            gate_phase(
                &ConnectionStatus::Ready,
                Some(WorkspaceScope::Synced),
                Some(&AuthState::SignedOut),
            ),
            GatePhase::SignIn
        );
        assert_eq!(
            gate_phase(
                &ConnectionStatus::Ready,
                Some(WorkspaceScope::Synced),
                Some(&AuthState::NeedsOrganization { user: user() }),
            ),
            GatePhase::OrgGate
        );
    }

    #[test]
    fn development_and_local_never_use_the_workos_gate() {
        for scope in [WorkspaceScope::Local, WorkspaceScope::Development] {
            for auth in [
                AuthState::SignedOut,
                AuthState::NeedsOrganization { user: user() },
                AuthState::SignedIn {
                    user: user(),
                    org_id: Some("org-1".into()),
                },
            ] {
                assert_eq!(
                    gate_phase(&ConnectionStatus::Ready, Some(scope), Some(&auth)),
                    GatePhase::Ready
                );
            }
        }
    }

    #[test]
    fn missing_scope_falls_back_to_a_synced_gate() {
        assert_eq!(
            gate_phase(&ConnectionStatus::Ready, None, None),
            GatePhase::SignIn
        );
    }
}

/// Parse an `AuthStatus` frame tolerantly. The engine currently serializes its
/// own enum (`{"_tag": "SignedIn", ...}`) while the proto type expects
/// `{"state": "signedIn", ...}` — accept both so either side can converge
/// without breaking a viewport.
pub fn parse_auth_state(value: &serde_json::Value) -> Option<AuthState> {
    if let Ok(state) = serde_json::from_value::<AuthState>(value.clone()) {
        return Some(state);
    }
    let tag = value.get("_tag").and_then(|t| t.as_str())?;
    let user = || -> Option<crate::UserProfile> {
        let u = value.get("user")?;
        Some(crate::UserProfile {
            id: u.get("id")?.as_str()?.to_string(),
            email: u.get("email")?.as_str()?.to_string(),
            name: u.get("name").and_then(|n| n.as_str()).map(str::to_string),
        })
    };
    match tag {
        "SignedOut" => Some(AuthState::SignedOut),
        "NeedsOrganization" => Some(AuthState::NeedsOrganization { user: user()? }),
        "SignedIn" => Some(AuthState::SignedIn {
            user: user()?,
            org_id: value
                .get("orgId")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Sidebar grouping
// ---------------------------------------------------------------------------

/// One grouped-by-project sidebar section.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatGroup<'a> {
    pub label: String,
    pub chats: Vec<&'a Chat>,
}

/// Project label for a chat: the basename of its cwd, or "No project".
pub fn project_label(cwd: Option<&str>) -> String {
    let Some(cwd) = cwd.map(str::trim).filter(|c| !c.is_empty()) else {
        return "No project".to_string();
    };
    if crate::projectless::is_projectless_cwd(Some(cwd)) {
        return "No project".to_string();
    }
    std::path::Path::new(cwd.trim_end_matches(['/', '\\']))
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| cwd.to_string())
}

/// Group chats by project label, preserving the incoming (recency) order both
/// for groups (by their most recent chat) and rows within a group. Pure.
pub fn group_chats<'a>(chats: impl IntoIterator<Item = &'a Chat>) -> Vec<ChatGroup<'a>> {
    let mut groups: Vec<ChatGroup<'a>> = Vec::new();
    for chat in chats {
        let label = project_label(chat.cwd.as_deref());
        match groups.iter_mut().find(|g| g.label == label) {
            Some(group) => group.chats.push(chat),
            None => groups.push(ChatGroup {
                label,
                chats: vec![chat],
            }),
        }
    }
    groups
}

/// Compact relative time ("now", "5m", "3h", "2d", "1w", …) — no "ago" suffix;
/// port of zeron's `formatTimeAgo`.
pub fn format_time_ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let s = now.signed_duration_since(then).num_seconds().max(0);
    // Under a minute reads as "now" — otherwise 45–59s floors to a bare "0m".
    if s < 60 {
        return "now".to_string();
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h");
    }
    let d = h / 24;
    if d < 7 {
        return format!("{d}d");
    }
    let w = d / 7;
    if w < 5 {
        return format!("{w}w");
    }
    let mo = d / 30;
    if mo < 12 {
        return format!("{mo}mo");
    }
    format!("{}y", d / 365)
}

/// Session-row sub-line, "project · branch" (zeron `chatLocation`): the repo
/// checkout identity. Either part may be missing; empty when both are. A
/// projectless chat names no project and no folder.
pub fn chat_location(chat: &Chat) -> Option<String> {
    let project = chat
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|c| !crate::projectless::is_projectless_cwd(Some(c)))
        .map(|c| project_label(Some(c)));
    let reference = chat
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    match (project, reference) {
        (Some(p), Some(r)) => Some(format!("{p} · {r}")),
        (Some(p), None) => Some(p),
        (None, Some(r)) => Some(r.to_string()),
        (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// Tool summaries (pure)
// ---------------------------------------------------------------------------

/// Collapse model-generated text onto ONE line for single-line surfaces (tool
/// chips, titles, previews): newlines, tabs and runs of whitespace become
/// single spaces, trimmed.
///
/// Both viewports need this for the same reason from opposite directions — gpui
/// breaks on a literal `\n` before its ellipsis logic, and a terminal cell grid
/// would take an embedded newline as a cursor move.
pub fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Per-kind chip label + one-line detail. Labels match zeron's `describeTool`
/// (tool-chip.tsx) exactly, so the two viewports name a tool identically.
pub fn tool_chip_content(call: &crate::ToolCall) -> (&'static str, String) {
    let (label, detail) = tool_chip_content_raw(call);
    (label, single_line(&detail))
}

fn tool_chip_content_raw(call: &crate::ToolCall) -> (&'static str, String) {
    use crate::ToolCall;
    match call {
        ToolCall::Exec { command } => ("Run", command.clone()),
        ToolCall::ReadFile { path } => ("Read", path.clone()),
        ToolCall::WriteFile { path, .. } => ("Write", path.clone()),
        ToolCall::EditFile { path, .. } => ("Edit", path.clone()),
        ToolCall::ApplyPatch { path, paths } => ("Patch", patch_display(path, paths)),
        ToolCall::Search { pattern, path } => (
            "Search",
            match path {
                Some(path) => format!("{pattern} in {path}"),
                None => pattern.clone(),
            },
        ),
        ToolCall::Glob { pattern } => ("Glob", pattern.clone()),
        ToolCall::WebFetch { url, .. } => ("Fetch", url.clone()),
        ToolCall::WebSearch { query } => ("Web", query.clone()),
        ToolCall::Todo { items } => {
            let done = items.iter().filter(|i| i.done).count();
            ("Todo", format!("{done}/{} done", items.len()))
        }
        ToolCall::Mcp { server, tool, .. } => ("MCP", format!("{server} · {tool}")),
        ToolCall::Task {
            description,
            subagent_type,
            ..
        } => (
            "Subagent",
            match subagent_type {
                Some(agent) => format!("{agent} · {description}"),
                None => description.clone(),
            },
        ),
        // Subagent spawns decode as Unknown named "Agent[: <description>]"
        // (every native driver's convention): label them "Agent" with the
        // description as the detail — "Tool · Agent: scan repo" read as two
        // labels fighting.
        ToolCall::Unknown { name, .. } => match name.strip_prefix("Agent: ") {
            Some(description) => ("Agent", description.to_owned()),
            None if name == "Agent" => ("Agent", String::new()),
            None => ("Tool", name.clone()),
        },
    }
}

/// Fraction of the context window at which the gauge starts warning.
///
/// A DISPLAY threshold, not a claim about behaviour: when an ACP provider
/// compacts is the provider CLI's business and it never tells us. (The web
/// console's gauge uses the same 0.85, but there it is a real number —
/// `LcmConfig.hard_threshold_percent`, where Company OS' own compaction
/// fires.) Here it only means "getting full".
pub const CONTEXT_ATTENTION_FRACTION: f32 = 0.85;

/// The context-window gauge for a session: how much of the model's window the
/// agent's live prompt occupies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextGauge {
    pub used_tokens: u64,
    pub window_tokens: u64,
    /// `used / window`, clamped to 0..=1 for drawing. A provider reporting
    /// more used than window (it happens across a compaction boundary) draws
    /// a full ring rather than an arc that wraps past itself.
    pub fraction: f32,
    pub over_threshold: bool,
}

impl ContextGauge {
    /// "62%" — the compact label beside the ring. Rounds toward the reader's
    /// intuition: never 0% while something is in the window, never 100% until
    /// it truly is.
    pub fn percent_label(&self) -> String {
        let pct = self.fraction * 100.0;
        if self.used_tokens > 0 && pct < 1.0 {
            return "<1%".into();
        }
        if pct > 99.0 && self.fraction < 1.0 {
            return "99%".into();
        }
        format!("{}%", pct.round() as u32)
    }

    /// "128K / 200K" — the exact figures, for the hover title.
    pub fn tokens_label(&self) -> String {
        format!(
            "{} / {} tokens",
            compact_tokens(self.used_tokens),
            compact_tokens(self.window_tokens)
        )
    }
}

/// 1_234 → "1.2K", 128_000 → "128K", 1_000_000 → "1M".
fn compact_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => {
            let k = n as f64 / 1_000.0;
            if k < 10.0 {
                format!("{k:.1}K")
            } else {
                format!("{}K", k.round() as u64)
            }
        }
        _ => {
            let m = n as f64 / 1_000_000.0;
            if m < 10.0 {
                format!("{m:.1}M")
            } else {
                format!("{}M", m.round() as u64)
            }
        }
    }
}

/// Read a session's context gauge. `None` when the harness has reported no
/// frame yet (no gauge at all beats a misleading 0%), or when the window is
/// unknown — there is no denominator to draw against.
pub fn context_gauge(session: Option<&Session>) -> Option<ContextGauge> {
    let session = session?;
    let window_tokens = session.context_window_tokens.filter(|w| *w > 0)?;
    let used_tokens = session.context_used_tokens?;
    if used_tokens == 0 {
        return None;
    }
    let fraction = (used_tokens as f32 / window_tokens as f32).clamp(0.0, 1.0);
    Some(ContextGauge {
        used_tokens,
        window_tokens,
        fraction,
        over_threshold: fraction >= CONTEXT_ATTENTION_FRACTION,
    })
}

/// One subagent dispatch, as the live indicator names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRun {
    /// What this subagent was asked to do.
    pub description: String,
    /// Its named persona, when the harness has one.
    pub subagent_type: Option<String>,
}

impl SubagentRun {
    /// The one-line label the indicator lists it under — "Explore · trace the
    /// retry ladder", or just the description when the harness names no type.
    pub fn label(&self) -> String {
        match &self.subagent_type {
            Some(agent) => format!("{agent} · {}", self.description),
            None => self.description.clone(),
        }
    }
}

/// The subagent dispatches of a turn, split by whether they are still running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentActivity {
    /// Dispatched and not yet reported back — what the working indicator
    /// counts and lists, in dispatch order.
    pub running: Vec<SubagentRun>,
    /// Already reported back, successfully.
    pub finished: usize,
    /// Reported back with an error.
    pub failed: usize,
}

impl SubagentActivity {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty() && self.finished == 0 && self.failed == 0
    }

    /// "3 subagents" / "1 subagent" — the count the indicator shows.
    pub fn running_label(&self) -> String {
        plural(self.running.len(), "subagent", "subagents")
    }
}

/// Reduce a turn's tool calls to its subagent activity.
///
/// Takes `(call, resolved, is_error)` triples so each viewport keeps its own
/// row model, like [`tool_group_summary`]. A dispatch counts as RUNNING until
/// its tool result lands: that is the only signal any harness gives us — a
/// nested agent's own tool loop never crosses the ACP session boundary.
pub fn subagent_activity<'a>(
    tools: impl IntoIterator<Item = (&'a crate::ToolCall, bool, bool)>,
) -> SubagentActivity {
    let mut activity = SubagentActivity::default();
    for (call, resolved, is_error) in tools {
        let crate::ToolCall::Task {
            description,
            subagent_type,
            ..
        } = call
        else {
            continue;
        };
        match (resolved, is_error) {
            (false, _) => activity.running.push(SubagentRun {
                description: single_line(description),
                subagent_type: subagent_type.clone(),
            }),
            (true, false) => activity.finished += 1,
            (true, true) => activity.failed += 1,
        }
    }
    activity
}

/// The ToolGroup summary line — "Ran 3 commands · edited 2 files".
///
/// Takes `(call, is_error)` pairs so each viewport can keep its own row model;
/// the summary itself is one implementation for both.
pub fn tool_group_summary(tools: &[(crate::ToolCall, bool)]) -> String {
    use crate::ToolCall;
    let mut commands = 0usize;
    let mut edited: Vec<&str> = Vec::new();
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut fetches = 0usize;
    let mut todos = 0usize;
    let mut subagents = 0usize;
    let mut other = 0usize;
    let mut failed = 0usize;
    for (call, is_error) in tools {
        if *is_error {
            failed += 1;
        }
        match call {
            ToolCall::Exec { .. } => commands += 1,
            ToolCall::WriteFile { path, .. } | ToolCall::EditFile { path, .. } => {
                if !edited.contains(&path.as_str()) {
                    edited.push(path);
                }
            }
            ToolCall::ApplyPatch { path, paths } => {
                for p in path
                    .iter()
                    .map(String::as_str)
                    .chain(paths.iter().map(String::as_str))
                {
                    if !edited.contains(&p) {
                        edited.push(p);
                    }
                }
                if path.is_none() && paths.is_empty() && !edited.contains(&"patch") {
                    edited.push("patch");
                }
            }
            ToolCall::ReadFile { .. } => reads += 1,
            ToolCall::Search { .. } | ToolCall::Glob { .. } | ToolCall::WebSearch { .. } => {
                searches += 1
            }
            ToolCall::WebFetch { .. } => fetches += 1,
            ToolCall::Todo { .. } => todos += 1,
            ToolCall::Task { .. } => subagents += 1,
            ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => other += 1,
        }
    }
    let mut segments: Vec<String> = Vec::new();
    if commands > 0 {
        segments.push(format!("ran {}", plural(commands, "command", "commands")));
    }
    if !edited.is_empty() {
        segments.push(format!("edited {}", plural(edited.len(), "file", "files")));
    }
    if reads > 0 {
        segments.push(format!("read {}", plural(reads, "file", "files")));
    }
    if searches > 0 {
        segments.push(format!("searched {}", plural(searches, "time", "times")));
    }
    if fetches > 0 {
        segments.push(format!("fetched {}", plural(fetches, "page", "pages")));
    }
    if todos > 0 {
        segments.push("updated todos".to_string());
    }
    if subagents > 0 {
        segments.push(format!(
            "delegated {}",
            plural(subagents, "subagent", "subagents")
        ));
    }
    if other > 0 {
        segments.push(format!("called {}", plural(other, "tool", "tools")));
    }
    if segments.is_empty() {
        segments.push(plural(tools.len(), "tool", "tools"));
    }
    if failed > 0 {
        segments.push(format!("{failed} failed"));
    }
    let mut summary = segments.join(" · ");
    // Capitalize the first segment only (zeron's style).
    if let Some(first) = summary.get(0..1) {
        let upper = first.to_uppercase();
        summary.replace_range(0..1, &upper);
    }
    summary
}

fn patch_display(path: &Option<String>, paths: &[String]) -> String {
    if let Some(path) = path {
        return path.clone();
    }
    match paths {
        [] => "workspace".into(),
        [path] => path.clone(),
        [first, second] => format!("2 files · {first}, {second}"),
        [first, second, rest @ ..] => {
            format!(
                "{} files · {first}, {second} +{} more",
                paths.len(),
                rest.len()
            )
        }
    }
}

#[cfg(test)]
mod tool_view_tests {
    use super::*;
    use crate::ToolCall;

    fn session_with(used: Option<u64>, window: Option<u64>) -> crate::Session {
        crate::Session {
            chat_id: "c1".into(),
            device_id: "d1".into(),
            status: crate::SessionStatus::Working,
            started_at: None,
            updated_at: chrono::Utc::now(),
            last_completed_turn: None,
            context_used_tokens: used,
            context_window_tokens: window,
            running_subagents: 0,
        }
    }

    #[test]
    fn the_context_gauge_needs_a_numerator_and_a_denominator() {
        assert!(context_gauge(None).is_none());
        assert!(context_gauge(Some(&session_with(None, Some(200_000)))).is_none());
        assert!(context_gauge(Some(&session_with(Some(1000), None))).is_none());
        // A zero window would divide by nothing; a zero prompt is not an
        // empty context, it is no measurement — both render nothing.
        assert!(context_gauge(Some(&session_with(Some(1000), Some(0)))).is_none());
        assert!(context_gauge(Some(&session_with(Some(0), Some(200_000)))).is_none());
    }

    #[test]
    fn the_context_gauge_reports_fraction_and_crosses_the_attention_threshold() {
        let low = context_gauge(Some(&session_with(Some(20_000), Some(200_000)))).unwrap();
        assert!((low.fraction - 0.1).abs() < 1e-6);
        assert!(!low.over_threshold);
        assert_eq!(low.percent_label(), "10%");
        assert_eq!(low.tokens_label(), "20K / 200K tokens");

        let high = context_gauge(Some(&session_with(Some(180_000), Some(200_000)))).unwrap();
        assert!(high.over_threshold, "90% is past the 85% attention mark");
        assert_eq!(high.percent_label(), "90%");
    }

    #[test]
    fn a_provider_over_its_own_window_draws_a_full_ring_not_a_wrapped_one() {
        let over = context_gauge(Some(&session_with(Some(220_000), Some(200_000)))).unwrap();
        assert_eq!(over.fraction, 1.0);
        assert!(over.over_threshold);
        // The raw counts survive for the hover card even though the arc caps.
        assert_eq!(over.used_tokens, 220_000);
        assert_eq!(over.tokens_label(), "220K / 200K tokens");
    }

    #[test]
    fn the_percent_label_never_rounds_away_the_two_ends() {
        // Something in the window never reads 0%…
        let sliver = context_gauge(Some(&session_with(Some(200), Some(1_000_000)))).unwrap();
        assert_eq!(sliver.percent_label(), "<1%");
        // …and nearly-full never reads 100% until it is.
        let nearly = context_gauge(Some(&session_with(Some(199_500), Some(200_000)))).unwrap();
        assert_eq!(nearly.percent_label(), "99%");
        let full = context_gauge(Some(&session_with(Some(200_000), Some(200_000)))).unwrap();
        assert_eq!(full.percent_label(), "100%");
    }

    #[test]
    fn compact_token_counts_stay_short_at_every_magnitude() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1_234), "1.2K");
        assert_eq!(compact_tokens(128_000), "128K");
        assert_eq!(compact_tokens(1_000_000), "1.0M");
        assert_eq!(compact_tokens(12_000_000), "12M");
    }

    fn task(description: &str, subagent_type: Option<&str>) -> ToolCall {
        ToolCall::Task {
            description: description.into(),
            subagent_type: subagent_type.map(str::to_owned),
            prompt: None,
        }
    }

    #[test]
    fn a_subagent_chip_names_its_persona_before_the_work() {
        assert_eq!(
            tool_chip_content(&task("trace the retry ladder", Some("Explore"))),
            ("Subagent", "Explore · trace the retry ladder".into())
        );
        assert_eq!(
            tool_chip_content(&task("trace the retry ladder", None)),
            ("Subagent", "trace the retry ladder".into())
        );
    }

    #[test]
    fn subagent_activity_splits_running_from_settled() {
        let a = task("audit migrations", Some("Explore"));
        let b = task("draft the plan", None);
        let c = task("run the suite", None);
        let d = task("check the gate", None);
        let activity = subagent_activity([
            (&a, false, false),
            (&b, false, false),
            (&c, true, false),
            (&d, true, true),
        ]);
        assert_eq!(activity.running.len(), 2);
        assert_eq!(activity.finished, 1);
        assert_eq!(activity.failed, 1);
        assert_eq!(activity.running_label(), "2 subagents");
        assert_eq!(activity.running[0].label(), "Explore · audit migrations");
        assert_eq!(activity.running[1].label(), "draft the plan");
    }

    #[test]
    fn a_turn_without_subagents_reports_nothing() {
        let exec = ToolCall::Exec {
            command: "cargo test".into(),
        };
        let activity = subagent_activity([(&exec, false, false)]);
        assert!(activity.is_empty());
        assert!(activity.running.is_empty());
    }

    #[test]
    fn a_multiline_description_collapses_for_the_indicator_row() {
        let wrapped = task("audit\nevery migration", None);
        let activity = subagent_activity([(&wrapped, false, false)]);
        assert_eq!(activity.running[0].description, "audit every migration");
    }

    #[test]
    fn the_group_summary_counts_delegated_subagents() {
        assert_eq!(
            tool_group_summary(&[
                (task("audit migrations", None), false),
                (task("draft the plan", None), false),
            ]),
            "Delegated 2 subagents"
        );
    }

    #[test]
    fn multi_file_patch_names_files_and_counts_each_in_the_group_summary() {
        let patch = ToolCall::ApplyPatch {
            path: None,
            paths: vec!["src/a.rs".into(), "src/b.rs".into()],
        };

        assert_eq!(
            tool_chip_content(&patch),
            ("Patch", "2 files · src/a.rs, src/b.rs".into())
        );
        assert_eq!(tool_group_summary(&[(patch, false)]), "Edited 2 files");
    }
}

/// The status-dot palette, as oklch triples (L, C, H°).
///
/// Colors live here rather than in the viewport because the *meaning* of a
/// dot is part of the protocol, not the presentation — a given status must
/// read the same on every surface. `zeron-ui` has the oklch→sRGB math.
pub mod dot {
    /// Running. Pink, not amber: the harsh yellow read as a warning, and running
    /// is routine (user request).
    pub const WORKING: (f32, f32, f32) = (0.718, 0.202, 349.761);
    /// Asking a question. Indigo — must read differently from "busy" at a glance.
    pub const AWAITING: (f32, f32, f32) = (0.673, 0.182, 276.935);
    /// Errored. Red-400.
    pub const ERRORED: (f32, f32, f32) = (0.704, 0.191, 22.216);
    /// Finished but unseen. Emerald — reads as "ready for you".
    pub const COMPLETED: (f32, f32, f32) = (0.765, 0.177, 163.223);
}

// ---------------------------------------------------------------------------
// Checkout selection (new sessions)
// ---------------------------------------------------------------------------

/// Where a new session runs (t3code's env-mode: `local | worktree`).
///
/// "Current worktree" is deliberately **not** a third mode — it is `Local` when
/// the picked ref already happens to be materialized as a worktree, in which
/// case the session reuses that checkout's path. Modelling it as three states
/// would let the UI hold a combination the engine cannot honour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CheckoutKind {
    /// The space's own folder — or the picked ref's existing worktree.
    #[default]
    Local,
    /// A fresh isolated worktree created off the picked base ref on send.
    NewWorktree,
}

/// The resolved on-send checkout action.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckoutPlan {
    /// Run in the space folder as-is. `branch` is the checkout's branch (the
    /// picked or current ref), carried onto `createChat` so the session names
    /// it from the first frame; `None` = refs never loaded.
    CurrentCheckout { branch: Option<String> },
    /// Reuse the picked ref's existing worktree (a cwd override; no git).
    ReuseWorktree { path: String, branch: String },
    /// `CreateWorktree` off `base` on send (the engine mints a `zeron/<name>`
    /// branch). `base: None` = refs never loaded — send falls back to the space
    /// folder rather than failing.
    NewWorktree { base: Option<String> },
}

/// Resolve the on-send action from the mode and the picked ref.
pub fn checkout_plan(kind: CheckoutKind, picked: Option<&crate::RepoRef>) -> CheckoutPlan {
    let name = picked.map(|r| r.name.clone());
    match kind {
        CheckoutKind::NewWorktree => CheckoutPlan::NewWorktree { base: name },
        CheckoutKind::Local => match picked.and_then(|r| r.worktree_path.clone()) {
            Some(path) => CheckoutPlan::ReuseWorktree {
                path,
                branch: name.unwrap_or_default(),
            },
            None => CheckoutPlan::CurrentCheckout { branch: name },
        },
    }
}

/// Label of the checkout-kind trigger (t3code `resolveEnvModeLabel`).
pub fn checkout_label(kind: CheckoutKind, picked: Option<&crate::RepoRef>) -> &'static str {
    match kind {
        CheckoutKind::NewWorktree => "New worktree",
        CheckoutKind::Local => {
            if picked.is_some_and(|r| r.worktree_path.is_some()) {
                "Current worktree"
            } else {
                "Current checkout"
            }
        }
    }
}

#[cfg(test)]
mod checkout_tests {
    use super::*;
    use crate::RepoRef;

    fn plain(name: &str) -> RepoRef {
        RepoRef {
            name: name.into(),
            current: false,
            worktree_path: None,
        }
    }

    fn materialized(name: &str, path: &str) -> RepoRef {
        RepoRef {
            name: name.into(),
            current: false,
            worktree_path: Some(path.into()),
        }
    }

    #[test]
    fn local_resolves_by_whether_the_ref_has_a_worktree() {
        // The same mode means two different things depending on the ref — which
        // is exactly why "current worktree" is not its own state.
        assert_eq!(
            checkout_plan(CheckoutKind::Local, Some(&plain("main"))),
            CheckoutPlan::CurrentCheckout {
                branch: Some("main".into())
            }
        );
        assert_eq!(
            checkout_plan(CheckoutKind::Local, Some(&materialized("feat", "/wt/feat"))),
            CheckoutPlan::ReuseWorktree {
                path: "/wt/feat".into(),
                branch: "feat".into()
            }
        );
        // No ref picked at all is still the space folder — with no branch to
        // stamp until refs load.
        assert_eq!(
            checkout_plan(CheckoutKind::Local, None),
            CheckoutPlan::CurrentCheckout { branch: None }
        );
    }

    #[test]
    fn new_worktree_carries_its_base_and_tolerates_none() {
        assert_eq!(
            checkout_plan(CheckoutKind::NewWorktree, Some(&plain("main"))),
            CheckoutPlan::NewWorktree {
                base: Some("main".into())
            }
        );
        // Refs never loaded: send falls back to the space folder rather than
        // failing, so the base is allowed to be absent.
        assert_eq!(
            checkout_plan(CheckoutKind::NewWorktree, None),
            CheckoutPlan::NewWorktree { base: None }
        );
    }

    #[test]
    fn labels_say_which_of_the_three_outcomes_you_will_get() {
        assert_eq!(
            checkout_label(CheckoutKind::Local, Some(&plain("main"))),
            "Current checkout"
        );
        assert_eq!(
            checkout_label(CheckoutKind::Local, Some(&materialized("f", "/wt/f"))),
            "Current worktree"
        );
        assert_eq!(
            checkout_label(CheckoutKind::NewWorktree, Some(&plain("main"))),
            "New worktree"
        );
    }
}
