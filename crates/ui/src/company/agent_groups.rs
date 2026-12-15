//! Zeron group rooms. Each visible agent reply comes from a Company OS task
//! run whose stored company_agent_id matches that room member.

use super::*;

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use company_os_viewport::{
    COMPANY_WORKFLOW_DASHBOARD_SCHEMA, CompanyWorkflowDashboardProjection, WorkflowRunProjection,
};
use gpui::{Context, Entity, Focusable, Render, SharedString, Subscription, Task, Window, div, px};
use serde_json::{Value, json};
use zeron_rpc::methods;

use crate::workflow_story::run_title;

pub(super) const CHAT_COLUMN_MAX_WIDTH: f32 = 640.0;

#[derive(Debug, Clone)]
pub enum CompanyAgentGroupsEvent {
    /// Leave Bots for the Home page.
    Close,
    /// Open one roster bot through its governed Company OS room.
    ChatWithBot(BotChatSeed),
    OpenConversation(String),
}

/// The pages behind the Bots bottom bar. Switching between them keeps the
/// person inside Bots; only the compose button starts a new chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotsSection {
    Bots,
    AgentChat,
    Sessions,
    Tasks,
}

/// Height the Bots bottom bar occupies, bottom margin included. Content
/// above it reserves this much so the bar never covers a row or composer.
pub(super) const BOTS_DOCK_CLEARANCE: f32 = 74.0;

impl gpui::EventEmitter<CompanyAgentGroupsEvent> for CompanyAgentGroupsPage {}

/// Immutable roster identity and display metadata for a bot entry point.
/// Company OS revalidates the roster ID before admitting assigned work; the
/// person's device credential initiates the task, never impersonates the bot.
#[derive(Debug, Clone, PartialEq)]
pub struct BotChatSeed {
    pub agent_id: String,
    pub name: String,
    pub handle: String,
    pub title: Option<String>,
    pub briefing: Option<String>,
}

impl BotChatSeed {
    pub(super) fn from_agent(agent: &CompanyAgentProjection) -> Self {
        let text = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        Self {
            agent_id: agent.agent_id.clone(),
            name: agent.name.trim().to_owned(),
            handle: agent_handle(&agent.name),
            title: text(&agent.title),
            briefing: text(&agent.briefing),
        }
    }

    /// The first message of the chat carries who the person is talking to,
    /// visibly, so the model answers as that bot from the first turn.
    pub fn fold_into(&self, text: &str) -> String {
        let mut header = format!("You are {} ({})", self.name, self.handle);
        if let Some(title) = &self.title {
            header.push_str(&format!(", {title}"));
        }
        header.push_str(", a Company OS bot, in a 1:1 chat.");
        if let Some(briefing) = &self.briefing {
            header.push('\n');
            header.push_str(briefing);
        }
        format!("{header}\n\n{text}")
    }
}

/// Bot and team rooms require the person's current Company OS sign-in.
const GROUP_ROOM_NEEDS_AGENT_TOKEN: &str =
    "Sign in to Company OS again to open or message bots and teams.";

fn group_room_error(error: String) -> String {
    if error.contains("HTTP 401") {
        GROUP_ROOM_NEEDS_AGENT_TOKEN.to_owned()
    } else {
        error
    }
}

/// Reopen the existing single-agent room by roster ID, so renaming a bot
/// never changes which conversation or authority the person reaches.
fn single_bot_room(groups: &[Value], agent_id: &str) -> Option<String> {
    groups.iter().find_map(|group| {
        let members = group.get("agents")?.as_array()?;
        if members.len() == 1 && members[0].get("agentId")?.as_str()? == agent_id {
            group.get("groupId")?.as_str().map(str::to_owned)
        } else {
            None
        }
    })
}

/// The roster's derived rows. Pure so search, presence and ordering are
/// testable without a window; the page renders exactly these.
#[derive(Debug, Default, PartialEq)]
struct RosterView {
    /// Active agents with a run in progress right now, in roster order.
    active_now: Vec<RosterAgent>,
    /// Group rooms, most recently active first.
    groups: Vec<RosterGroup>,
    /// Every active agent, with its latest attributed run as the preview.
    team: Vec<RosterAgent>,
}

#[derive(Debug, Clone, PartialEq)]
struct RosterAgent {
    agent_id: String,
    name: String,
    handle: String,
    title: Option<String>,
    /// Latest run title attributed to this agent, and when it started.
    preview: Option<(String, DateTime<Utc>)>,
}

#[derive(Debug, Clone, PartialEq)]
struct RosterGroup {
    group_id: String,
    title: String,
    /// Member agent names, in membership order (avatars + search).
    members: Vec<String>,
    /// Newest message, or the room's creation when it has never spoken.
    active_at: Option<DateTime<Utc>>,
}

/// `@handle` for an agent: its roster name lowercased, runs of anything but
/// letters and digits collapsed to one `-`.
fn agent_handle(name: &str) -> String {
    let mut handle = String::from("@");
    for c in name.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            handle.push(c);
        } else if !handle.ends_with('-') && handle.len() > 1 {
            handle.push('-');
        }
    }
    handle.trim_end_matches('-').to_owned()
}

/// The final `@token` is the agent picker query, provided it starts a token.
fn mention_query(text: &str) -> Option<(usize, &str)> {
    let start = text.rfind('@')?;
    if start > 0
        && !text[..start]
            .chars()
            .last()
            .is_some_and(char::is_whitespace)
    {
        return None;
    }
    let query = &text[start + 1..];
    (!query.chars().any(char::is_whitespace)).then_some((start, query))
}

fn parse_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn run_in_progress(run: &WorkflowRunProjection) -> bool {
    !run.terminal && matches!(run.status.as_str(), "running" | "in_progress" | "active")
}

/// A roster agent with no adapter has nothing that executes its tasks, so a
/// group message to it is never picked up.
fn has_runtime(agent: &CompanyAgentProjection) -> bool {
    agent
        .adapter_type
        .as_deref()
        .is_some_and(|adapter| !adapter.trim().is_empty())
}

/// Warn in a room before anyone waits on an agent that cannot answer.
fn no_runtime_notice(no_runtime: &[String], members: usize) -> Option<String> {
    match no_runtime {
        [] => None,
        _ if no_runtime.len() == members && members > 1 => Some(
            "None of these agents has a runtime attached, so nobody will reply here.".to_owned(),
        ),
        [name] if members == 1 => Some(format!(
            "{name} has no runtime attached, so it won't reply here."
        )),
        [name] => Some(format!("{name} has no runtime attached and won't reply.")),
        names => Some(format!(
            "{} have no runtime attached and won't reply.",
            names.join(", ")
        )),
    }
}

/// Build the roster from the governed roster, the group list, and the
/// workflow dashboard's recent runs (server order, newest first). A query
/// matches names, titles, roles and handles case-insensitively; a leading
/// `@` searches handles. Groups also match on their members' names.
fn roster_view(
    agents: &[CompanyAgentProjection],
    groups: &[Value],
    runs: &[WorkflowRunProjection],
    query: &str,
) -> RosterView {
    let query = query.trim().to_lowercase();
    let wanted = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
    let team = agents
        .iter()
        .filter(|agent| agent.status == "active")
        .map(|agent| RosterAgent {
            agent_id: agent.agent_id.clone(),
            name: agent.name.clone(),
            handle: agent_handle(&agent.name),
            title: agent.title.clone().filter(|title| !title.trim().is_empty()),
            preview: runs
                .iter()
                .find(|run| run.company_agent_id.as_deref() == Some(agent.agent_id.as_str()))
                .and_then(|run| Some((run_title(run), parse_time(Some(&run.started_at))?))),
        })
        .filter(|agent| {
            let role = agents
                .iter()
                .find(|a| a.agent_id == agent.agent_id)
                .map(|a| a.role.as_str())
                .unwrap_or_default();
            wanted(&agent.handle)
                || (!query.starts_with('@')
                    && (wanted(&agent.name)
                        || wanted(role)
                        || agent.title.as_deref().is_some_and(wanted)))
        })
        .collect::<Vec<_>>();
    let active_now = team
        .iter()
        .filter(|agent| {
            runs.iter().any(|run| {
                run.company_agent_id.as_deref() == Some(agent.agent_id.as_str())
                    && run_in_progress(run)
            })
        })
        .cloned()
        .collect();
    let mut rows = groups
        .iter()
        .filter_map(|group| {
            let group_id = group.get("groupId")?.as_str()?.to_owned();
            let title = group
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Group")
                .to_owned();
            let members = group
                .get("agents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|agent| agent.get("agentName")?.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            let active_at = parse_time(group.get("lastActivityAt").and_then(Value::as_str))
                .or_else(|| parse_time(group.get("createdAt").and_then(Value::as_str)));
            Some(RosterGroup {
                group_id,
                title,
                members,
                active_at,
            })
        })
        .filter(|group| {
            if query.starts_with('@') {
                group.members.iter().any(|name| wanted(&agent_handle(name)))
            } else {
                wanted(&group.title) || group.members.iter().any(|name| wanted(name))
            }
        })
        .collect::<Vec<_>>();
    // Newest activity first; rooms with no known time sink, ties keep the
    // server's order.
    rows.sort_by(|a, b| b.active_at.cmp(&a.active_at));
    RosterView {
        active_now,
        groups: rows,
        team,
    }
}

/// The engine's group-title limit, in characters.
const GROUP_TITLE_LIMIT: usize = 80;

/// Title for a group created without one: its members' names in roster
/// order, cut to the engine's limit.
fn default_group_title(agents: &[CompanyAgentProjection], selected: &HashSet<String>) -> String {
    let names = agents
        .iter()
        .filter(|agent| selected.contains(&agent.agent_id))
        .map(|agent| agent.name.trim())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    if names.is_empty() {
        return "Group".to_owned();
    }
    if names.chars().count() <= GROUP_TITLE_LIMIT {
        return names;
    }
    let cut = names
        .chars()
        .take(GROUP_TITLE_LIMIT - 1)
        .collect::<String>();
    format!("{}…", cut.trim_end().trim_end_matches(','))
}

pub struct CompanyAgentGroupsPage {
    state: Entity<AppState>,
    world_controls: Option<Entity<super::world::WorldControls>>,
    title_input: Entity<ComposerInput>,
    message_input: Entity<ComposerInput>,
    search_input: Entity<ComposerInput>,
    agents: Vec<CompanyAgentProjection>,
    groups: Vec<Value>,
    runs: Vec<WorkflowRunProjection>,
    selected_agents: HashSet<String>,
    current_id: Option<String>,
    current: Option<Value>,
    opening_agent: Option<(String, String)>,
    sessions_open: bool,
    creating: bool,
    busy: bool,
    status: Option<SharedString>,
    /// The last roster refresh failed; the status line offers a retry.
    refresh_failed: bool,
    transcript_scroll: gpui::ScrollHandle,
    /// Messages and finished replies last rendered; growth scrolls to the end.
    transcript_seen: (usize, usize),
    pending_send: Option<(String, String, String)>,
    request: Option<Task<()>>,
    poll: Option<Task<()>>,
    _title_observation: Subscription,
    _message_observation: Subscription,
    _search_observation: Subscription,
    _submit: Subscription,
}

impl CompanyAgentGroupsPage {
    pub fn new(
        state: Entity<AppState>,
        cached_roster: Option<CompanyAgentsProjection>,
        cx: &mut Context<Self>,
    ) -> Self {
        let title_input = cx.new(|cx| ComposerInput::new("Name this group (optional)…", cx));
        let message_input = cx.new(|cx| ComposerInput::new("Message the selected agents…", cx));
        let title_observation = cx.observe(&title_input, |_, _, cx| cx.notify());
        let message_observation = cx.observe(&message_input, |_, _, cx| cx.notify());
        let search_input = cx.new(|cx| {
            ComposerInput::new("Search bots or @handles", cx)
                .with_single_line()
                .with_accessibility_role(gpui::Role::SearchInput)
        });
        let search_observation = cx.observe(&search_input, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&message_input, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.send(cx);
            }
        });
        Self {
            state,
            world_controls: None,
            title_input,
            message_input,
            search_input,
            agents: cached_roster
                .map(|roster| roster.agents)
                .unwrap_or_default(),
            groups: Vec::new(),
            runs: Vec::new(),
            selected_agents: HashSet::new(),
            current_id: None,
            current: None,
            opening_agent: None,
            sessions_open: false,
            creating: false,
            busy: false,
            status: None,
            refresh_failed: false,
            transcript_scroll: gpui::ScrollHandle::new(),
            transcript_seen: (0, 0),
            pending_send: None,
            request: None,
            poll: None,
            _title_observation: title_observation,
            _message_observation: message_observation,
            _search_observation: search_observation,
            _submit: submit,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Connecting to Company OS…".into());
            cx.notify();
            return;
        };
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                let roster = client
                    .call(methods::READ_COMPANY_AGENTS, json!({}))
                    .await
                    .map_err(|error| error.to_string())?;
                let agents = serde_json::from_value::<CompanyAgentsProjection>(roster)
                    .map_err(|error| format!("Invalid company roster: {error}"))?
                    .agents;
                // The roster is the primary Bots surface. A channels/groups
                // outage must not blank it, especially on a fresh install.
                let groups = client
                    .call(methods::LIST_COMPANY_AGENT_GROUPS, json!({}))
                    .await
                    .ok()
                    .and_then(|value| value.get("groups").and_then(Value::as_array).cloned());
                // Presence and previews are best-effort: the roster and its
                // rooms still render when the workflow dashboard is down.
                let runs = client
                    .call(methods::READ_COMPANY_WORKFLOWS, json!({}))
                    .await
                    .ok()
                    .and_then(|value| {
                        serde_json::from_value::<CompanyWorkflowDashboardProjection>(value).ok()
                    })
                    .filter(|dashboard| dashboard.schema == COMPANY_WORKFLOW_DASHBOARD_SCHEMA)
                    .map(|dashboard| dashboard.runs)
                    .unwrap_or_default();
                Ok::<_, String>((agents, groups, runs))
            }
            .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok((agents, groups, runs)) => {
                        let groups_unavailable = groups.is_none();
                        page.agents = agents;
                        if let Some(groups) = groups {
                            page.groups = groups;
                        }
                        page.runs = runs;
                        page.refresh_failed = groups_unavailable;
                        page.status = groups_unavailable
                            .then_some("Group conversations couldn't be loaded.".into());
                    }
                    Err(_) => {
                        page.refresh_failed = true;
                        page.status = Some("Bots couldn't be loaded.".into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.selected_agents.is_empty() || self.busy {
            return;
        }
        let typed = self.title_input.read(cx).text().trim().to_owned();
        let title = if typed.is_empty() {
            default_group_title(&self.agents, &self.selected_agents)
        } else {
            typed
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let agent_ids = self.selected_agents.iter().cloned().collect::<Vec<_>>();
        self.busy = true;
        let direct = self.opening_agent.clone();
        self.status = Some(
            if direct.is_some() {
                "Opening conversation…"
            } else {
                "Creating the group…"
            }
            .into(),
        );
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                // A Home shortcut can arrive before the Bots directory has loaded.
                // Check existing rooms before creating a one-person conversation.
                if let Some((id, _)) = direct {
                    let directory = client
                        .call(methods::LIST_COMPANY_AGENT_GROUPS, json!({}))
                        .await
                        .map_err(|error| error.to_string())?;
                    let groups = directory["groups"]
                        .as_array()
                        .ok_or("Couldn’t load conversations")?;
                    if let Some(group_id) = single_bot_room(groups, &id) {
                        let room = client
                            .call(
                                methods::READ_COMPANY_AGENT_GROUP,
                                json!({"groupId": group_id}),
                            )
                            .await
                            .map_err(|error| error.to_string())?;
                        return Ok((group_id, groups.clone(), room));
                    }
                }
                let created = client
                    .call(
                        methods::CREATE_COMPANY_AGENT_GROUP,
                        json!({"title":title,"agentIds":agent_ids}),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                let group_id = created
                    .get("groupId")
                    .and_then(Value::as_str)
                    .ok_or("Company OS returned no group ID")?
                    .to_owned();
                let groups = client
                    .call(methods::LIST_COMPANY_AGENT_GROUPS, json!({}))
                    .await
                    .map_err(|error| error.to_string())?
                    .get("groups")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let room = client
                    .call(
                        methods::READ_COMPANY_AGENT_GROUP,
                        json!({"groupId":group_id}),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                Ok::<_, String>((group_id, groups, room))
            }
            .await;
            this.update(cx, |page, cx| {
                page.busy = false;
                page.opening_agent = None;
                match result {
                    Ok((group_id, groups, room)) => {
                        page.groups = groups;
                        page.current_id = Some(group_id);
                        page.current = Some(room);
                        page.creating = false;
                        page.selected_agents.clear();
                        page.title_input
                            .update(cx, |input, cx| input.set_text("", cx));
                        page.status = None;
                        page.transcript_seen = (0, 0);
                        page.message_input.update(cx, |input, cx| {
                            input.set_placeholder("Message the group…", cx)
                        });
                        page.start_poll(cx);
                    }
                    Err(error) => page.status = Some(group_room_error(error).into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn open(&mut self, group_id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.current_id = Some(group_id.clone());
        self.current = None;
        self.opening_agent = None;
        self.creating = false;
        self.poll = None;
        self.transcript_seen = (0, 0);
        self.status = Some("Loading group…".into());
        self.message_input.update(cx, |input, cx| {
            input.set_placeholder("Message the group…", cx)
        });
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::READ_COMPANY_AGENT_GROUP,
                    json!({"groupId":group_id}),
                )
                .await
                .map_err(|error| error.to_string());
            this.update(cx, |page, cx| {
                if page.current_id.as_deref() != Some(group_id.as_str()) {
                    return;
                }
                match result {
                    Ok(room) => {
                        page.current = Some(room);
                        page.status = None;
                        page.start_poll(cx);
                    }
                    Err(error) => page.status = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// A bot chat is a one-agent Company OS room. Its tasks are assigned to
    /// the immutable roster ID and use the same governed executor as teams.
    pub(super) fn open_agent(&mut self, agent_id: String, _name: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.state.read(cx).engine().is_none() {
            self.status = Some("Reconnect to Company OS to open a conversation.".into());
            cx.notify();
            return;
        }
        let Some(agent) = self
            .agents
            .iter()
            .find(|agent| agent.agent_id == agent_id && agent.status == "active")
        else {
            self.status = Some("This bot is no longer active in this company.".into());
            cx.notify();
            return;
        };
        let name = agent.name.clone();
        if self.current_id.is_some() && !self.message_input.read(cx).text().trim().is_empty() {
            self.status =
                Some("Finish or clear the draft in this conversation before switching.".into());
            cx.notify();
            return;
        }
        if let Some(group_id) = single_bot_room(&self.groups, &agent_id) {
            self.open(group_id, cx);
            return;
        }
        self.selected_agents.clear();
        self.current = None;
        self.current_id = None;
        self.poll = None;
        self.opening_agent = Some((agent_id.clone(), name.clone()));
        self.selected_agents.insert(agent_id);
        self.title_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.create(cx);
    }

    fn start_poll(&mut self, cx: &mut Context<Self>) {
        let Some(group_id) = self.current_id.clone() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(5))
                    .await;
                let result = engine
                    .client()
                    .call(
                        methods::READ_COMPANY_AGENT_GROUP,
                        json!({"groupId":group_id}),
                    )
                    .await;
                let still_open = this
                    .update(cx, |page, cx| {
                        if page.current_id.as_deref() != Some(group_id.as_str()) {
                            return false;
                        }
                        match result {
                            Ok(room) => {
                                page.current = Some(room);
                                page.status = None;
                            }
                            Err(error) => {
                                page.status = Some(
                                    format!("Couldn't refresh this group, retrying: {error}")
                                        .into(),
                                );
                            }
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !still_open {
                    break;
                }
            }
        }));
    }

    fn close_current(&mut self, cx: &mut Context<Self>) {
        if self.opening_agent.is_some() {
            self.request = None;
            self.busy = false;
        }
        self.current = None;
        self.current_id = None;
        self.opening_agent = None;
        self.poll = None;
        self.status = None;
        self.message_input.update(cx, |input, cx| {
            input.set_text("", cx);
            input.set_placeholder("Message the selected agents…", cx);
        });
        cx.notify();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(group_id) = self.current_id.clone() else {
            return;
        };
        let content = self.message_input.read(cx).text().trim().to_owned();
        if content.is_empty() || self.busy {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let idempotency_key = match &self.pending_send {
            Some((pending_group, pending_content, key))
                if pending_group == &group_id && pending_content == &content =>
            {
                key.clone()
            }
            _ => uuid::Uuid::new_v4().to_string(),
        };
        self.pending_send = Some((group_id.clone(), content.clone(), idempotency_key.clone()));
        self.busy = true;
        self.status = None;
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                client
                    .call(
                        methods::SEND_COMPANY_AGENT_GROUP_TURN,
                        json!({"groupId":group_id,"content":content,
                           "idempotencyKey":idempotency_key}),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                client
                    .call(
                        methods::READ_COMPANY_AGENT_GROUP,
                        json!({"groupId":group_id}),
                    )
                    .await
                    .map_err(|error| error.to_string())
            }
            .await;
            this.update(cx, |page, cx| {
                page.busy = false;
                if result.is_ok() {
                    page.pending_send = None;
                }
                if page.current_id.as_deref() != Some(group_id.as_str()) {
                    page.status = None;
                    cx.notify();
                    return;
                }
                match result {
                    Ok(room) => {
                        page.current = Some(room);
                        page.message_input
                            .update(cx, |input, cx| input.set_text("", cx));
                        page.status = None;
                    }
                    Err(error) => page.status = Some(group_room_error(error).into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn render_conversation(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let group_id = self.current_id.clone().unwrap_or_default();
        let roster_group = self
            .groups
            .iter()
            .find(|group| group.get("groupId").and_then(Value::as_str) == Some(group_id.as_str()));
        let group_title = self
            .current
            .as_ref()
            .and_then(|room| room.get("title"))
            .and_then(Value::as_str)
            .or_else(|| {
                roster_group
                    .and_then(|group| group.get("title"))
                    .and_then(Value::as_str)
            })
            .or_else(|| self.opening_agent.as_ref().map(|(_, name)| name.as_str()))
            .unwrap_or("Group")
            .to_owned();
        let member_names = self
            .current
            .as_ref()
            .and_then(|room| room.get("members"))
            .and_then(Value::as_array)
            .map(|members| {
                members
                    .iter()
                    .filter(|member| {
                        member.get("principal_kind").and_then(Value::as_str)
                            == Some("company_agent")
                    })
                    .filter_map(|member| member.get("agentName").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .or_else(|| {
                roster_group
                    .and_then(|group| group.get("agents"))
                    .and_then(Value::as_array)
                    .map(|agents| {
                        agents
                            .iter()
                            .filter_map(|agent| agent.get("agentName").and_then(Value::as_str))
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
            })
            .or_else(|| {
                self.opening_agent
                    .as_ref()
                    .map(|(_, name)| vec![name.clone()])
            })
            .unwrap_or_default();
        // An untitled group is already named after its members, so the line
        // under the title only lists them when the title says something else.
        let names_line = member_names.join(", ");
        let member_line = match member_names.len() {
            0 => "Loading members…".to_owned(),
            _ if group_title != names_line => names_line.clone(),
            1 => "1 agent".to_owned(),
            n => format!("{n} agents"),
        };
        let no_runtime = self
            .current
            .as_ref()
            .and_then(|room| room.get("members"))
            .and_then(Value::as_array)
            .map(|members| {
                members
                    .iter()
                    .filter_map(|member| {
                        let principal = member.get("principal")?.as_str()?;
                        let agent = self
                            .agents
                            .iter()
                            .find(|agent| agent.agent_id == principal)?;
                        (!has_runtime(agent)).then(|| agent.name.clone())
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let runtime_notice = no_runtime_notice(&no_runtime, member_names.len());
        let can_send = self.current_id.is_some()
            && !self.busy
            && !self.message_input.read(cx).text().trim().is_empty();
        let back = div()
            .id("company-agent-groups-back")
            .role(gpui::Role::Button)
            .aria_label("Back to Bots")
            .tab_index(0)
            .size(px(36.0))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .focus_visible(|style| style.bg(theme.element_hover))
            .on_click(cx.listener(|page, _, _, cx| {
                page.close_current(cx);
            }))
            .child(
                crate::icons::icon(crate::icons::ARROW_LEFT)
                    .size(px(18.0))
                    .text_color(theme.text_muted),
            );
        let header = div()
            .w_full()
            .px(px(10.0))
            .pb(px(10.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .border_b_1()
            .border_color(theme.border.opacity(0.55))
            .child(back)
            .child(bot_member_stack(&member_names, 32.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(group_title.clone())),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(member_line)),
                    ),
            );
        let transcript = self
            .current
            .as_ref()
            .and_then(|room| room.get("messages"))
            .and_then(Value::as_array);
        let mut root = div()
            .id("company-agent-groups-conversation")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .relative()
            .pt(px(6.0))
            .on_key_down(cx.listener(|page, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    page.close_current(cx);
                }
            }))
            .child(header);
        if let Some(notice) = runtime_notice {
            root = root.child(
                div()
                    .w_full()
                    .max_w(px(CHAT_COLUMN_MAX_WIDTH))
                    .mx_auto()
                    .mt(px(12.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(12.0))
                    .bg(theme.warning_muted)
                    .text_size(px(13.0))
                    .line_height(px(19.0))
                    .text_color(theme.text)
                    .child(SharedString::from(notice)),
            );
        }
        let now = Utc::now();
        if let Some(messages) = transcript {
            if messages.is_empty() {
                root = root.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(12.0))
                        .child(bot_member_stack(&member_names, 56.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .text_color(theme.text_muted)
                                .child(if member_names.len() == 1 {
                                    "Say hello. Each message becomes a task for this agent."
                                } else {
                                    "Say hello. Every agent here gets each message as its own task."
                                }),
                        ),
                );
            } else {
                let replied = messages
                    .iter()
                    .flat_map(|message| {
                        message
                            .get("replies")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                    })
                    .filter(|reply| reply.get("reply").and_then(Value::as_str).is_some())
                    .count();
                let seen = (messages.len(), replied);
                if seen != self.transcript_seen {
                    self.transcript_seen = seen;
                    self.transcript_scroll.scroll_to_bottom();
                }
                root = root.child(
                    div()
                        .id("company-agent-group-transcript")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .max_w(px(CHAT_COLUMN_MAX_WIDTH))
                        .mx_auto()
                        .overflow_y_scroll()
                        .track_scroll(&self.transcript_scroll)
                        .flex()
                        .flex_col()
                        .gap(px(28.0))
                        .px(px(8.0))
                        .pt(px(20.0))
                        .pb(px(24.0))
                        .children(messages.iter().enumerate().map(|(index, message)| {
                            render_group_message(message, index, now, theme)
                        })),
                );
            }
        } else {
            let loading = self
                .status
                .clone()
                .unwrap_or_else(|| "Loading group…".into());
            root = root.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(loading),
            );
        }
        // Send and refresh failures used to be stored and never shown once a
        // transcript existed; they sit right above the composer instead.
        if transcript.is_some()
            && let Some(status) = self.status.clone()
        {
            root = root.child(
                div()
                    .w_full()
                    .max_w(px(CHAT_COLUMN_MAX_WIDTH))
                    .mx_auto()
                    .px(px(22.0))
                    .pb(px(8.0))
                    .text_size(px(12.0))
                    .text_color(theme.danger)
                    .child(status),
            );
        }
        if self.opening_agent.is_some() {
            return root.into_any_element();
        }
        let focus_input = self.message_input.clone();
        let send = div()
            .id("company-agent-group-send")
            .role(gpui::Role::Button)
            .aria_label("Send to agent group")
            .tab_index(if can_send { 0 } else { -1 })
            .size(px(34.0))
            .flex_none()
            .rounded_full()
            .bg(theme.text)
            .text_color(theme.bg)
            .flex()
            .items_center()
            .justify_center()
            .when(can_send, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.86))
                    .on_click(cx.listener(|page, _, _, cx| page.send(cx)))
            })
            .when(!can_send, |button| button.opacity(0.5))
            .child(
                crate::icons::icon(crate::icons::ARROW_UP)
                    .size(px(18.0))
                    .text_color(theme.bg),
            );
        let composer = div()
            .w_full()
            .max_w(px(CHAT_COLUMN_MAX_WIDTH))
            .mx_auto()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(32.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.0))
                    .child(self.message_input.clone())
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&focus_input.focus_handle(cx), cx);
                    }),
            )
            .child(send);
        root = root.child(
            div()
                .w_full()
                .flex_none()
                .flex()
                .justify_center()
                .px(px(16.0))
                .pb(px(12.0))
                .child(composer),
        );
        if member_names.len() == 1 {
            if let Some((at_start, query)) = mention_query(self.message_input.read(cx).text()) {
                let query = query.to_lowercase();
                let suggestions = self
                    .agents
                    .iter()
                    .filter(|agent| agent.status == "active")
                    .filter_map(|agent| {
                        let handle = agent_handle(&agent.name);
                        (query.is_empty()
                            || handle.to_lowercase().contains(&format!("@{query}"))
                            || agent.name.to_lowercase().contains(&query))
                        .then(|| {
                            (
                                agent.agent_id.clone(),
                                agent.name.clone(),
                                handle,
                                agent.title.clone(),
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                if !suggestions.is_empty() {
                    let count = suggestions.len();
                    let picker = div()
                        .id("company-agent-mention-picker")
                        .absolute()
                        .left(px(18.0))
                        .right(px(18.0))
                        .max_w(px(CHAT_COLUMN_MAX_WIDTH))
                        .mx_auto()
                        .bottom(px(64.0))
                        .max_h(px(390.0))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded(px(20.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.surface_card)
                        .shadow_lg()
                        .child(
                            div()
                                .flex_none()
                                .px(px(18.0))
                                .pt(px(14.0))
                                .pb(px(8.0))
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(format!("{count} matches"))),
                        )
                        .child(
                            div()
                                .id("company-agent-mention-results")
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .px(px(8.0))
                                .pb(px(8.0))
                                .children(suggestions.into_iter().map(
                                    |(agent_id, name, handle, title)| {
                                        let label = handle.clone();
                                        let display = title
                                            .filter(|title| !title.trim().is_empty())
                                            .unwrap_or_else(|| name.clone());
                                        div()
                                            .id(SharedString::from(format!(
                                                "mention-agent-{agent_id}"
                                            )))
                                            .role(gpui::Role::Button)
                                            .aria_label(SharedString::from(format!(
                                                "Mention {name}"
                                            )))
                                            .tab_index(0)
                                            .w_full()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(px(12.0))
                                            .px(px(10.0))
                                            .py(px(9.0))
                                            .rounded(px(12.0))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(theme.element_hover))
                                            .on_click(cx.listener(move |page, _, _, cx| {
                                                let draft =
                                                    page.message_input.read(cx).text().to_owned();
                                                let replacement =
                                                    format!("{}{} ", &draft[..at_start], label);
                                                page.message_input.update(cx, |input, cx| {
                                                    input.set_text(replacement, cx)
                                                });
                                            }))
                                            .child(bot_avatar_element(&name, 38.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(14.0))
                                                            .font_weight(gpui::FontWeight::MEDIUM)
                                                            .child(SharedString::from(handle)),
                                                    )
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .text_size(px(12.0))
                                                            .text_color(theme.text_muted)
                                                            .child(SharedString::from(display)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .text_size(px(10.0))
                                                    .text_color(theme.text_faint)
                                                    .child("BOT"),
                                            )
                                    },
                                )),
                        );
                    root = root.child(picker);
                }
            }
        }
        root.into_any_element()
    }

    /// Show the Sessions list (true) or the Bots roster (false).
    pub fn set_sessions_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.sessions_open == open {
            return;
        }
        self.sessions_open = open;
        self.creating = false;
        self.search_input.update(cx, |input, cx| {
            input.set_text("", cx);
            input.set_placeholder(
                if open {
                    "Search sessions"
                } else {
                    "Search bots or @handles"
                },
                cx,
            );
        });
        cx.notify();
    }

    pub fn showing_group(&self) -> bool {
        self.current_id.is_some() || self.opening_agent.is_some()
    }

    pub fn pause(&mut self) {
        self.poll = None;
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        if self.current_id.is_some() && self.poll.is_none() {
            self.start_poll(cx);
        }
    }
}

impl Render for CompanyAgentGroupsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        if let Some(controls) = &self.world_controls {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("world-back-to-bots")
                        .role(gpui::Role::Button)
                        .aria_label("Back to Bots")
                        .tab_index(0)
                        .p(px(12.0))
                        .cursor_pointer()
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.world_controls = None;
                            cx.notify();
                        }))
                        .child("Back to Bots"),
                )
                .child(controls.clone())
                .into_any_element();
        }
        if self.showing_group() {
            return self.render_conversation(&theme, cx);
        }
        let header = div()
            .w_full()
            .flex_none()
            .px(px(18.0))
            .pt(px(10.0))
            .pb(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("company-agent-groups-close")
                    .role(gpui::Role::Button)
                    .aria_label("Back to Home")
                    .tab_index(0)
                    .size(px(40.0))
                    .flex_none()
                    .rounded_full()
                    .bg(theme.surface_card)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyAgentGroupsEvent::Close)))
                    .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            cx.emit(CompanyAgentGroupsEvent::Close);
                        }
                    }))
                    .child(
                        crate::icons::icon(crate::icons::ARROW_LEFT)
                            .size(px(20.0))
                            .text_color(theme.text),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .text_center()
                    .text_size(px(18.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if self.sessions_open {
                        "Sessions"
                    } else {
                        "Bots"
                    }),
            )
            .child(if self.sessions_open {
                div().size(px(40.0)).flex_none().into_any_element()
            } else {
                div()
                    .id("company-agent-group-new")
                    .role(gpui::Role::Button)
                    .aria_label(if self.creating {
                        "Cancel new group"
                    } else {
                        "New group"
                    })
                    .tab_index(0)
                    .size(px(40.0))
                    .flex_none()
                    .rounded_full()
                    .bg(theme.surface_card)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .focus_visible(|style| style.bg(theme.element_hover))
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.creating = !page.creating;
                        cx.notify();
                    }))
                    .child(
                        crate::icons::icon(if self.creating {
                            crate::icons::CLOSE
                        } else {
                            crate::icons::USERS_GROUP
                        })
                        .size(px(20.0))
                        .text_color(theme.text),
                    )
                    .into_any_element()
            });
        let header = header.child(
            div()
                .id("bots-world-permissions")
                .role(gpui::Role::Button)
                .aria_label("World permissions")
                .tab_index(0)
                .cursor_pointer()
                .on_click(cx.listener(|page, _, _, cx| {
                    let state = page.state.clone();
                    let agents = page.agents.clone();
                    let controls = cx.new(|cx| super::world::WorldControls::new(state, agents, cx));
                    controls.update(cx, |controls, cx| controls.refresh(cx));
                    page.world_controls = Some(controls);
                    cx.notify();
                }))
                .child("World permissions"),
        );
        let shell = div()
            .id("company-agent-groups")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .relative()
            .on_key_down(cx.listener(|page, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    // Escape backs out of the group picker before leaving Bots.
                    if page.creating {
                        page.creating = false;
                        cx.notify();
                    } else {
                        cx.emit(CompanyAgentGroupsEvent::Close);
                    }
                }
            }))
            .child(header);
        let mut root = div()
            .id("company-agent-groups-content")
            .w_full()
            .max_w(px(CHAT_COLUMN_MAX_WIDTH))
            .mx_auto()
            .flex_1()
            .min_h_0()
            .px(px(24.0))
            .pt(px(8.0))
            .pb(px(154.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.0));
        if let Some(status) = self.status.clone() {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(status)
                    .when(self.refresh_failed, |row| {
                        row.child(
                            div()
                                .id("company-agent-groups-retry")
                                .role(gpui::Role::Button)
                                .aria_label("Try loading Bots again")
                                .tab_index(0)
                                .cursor_pointer()
                                .text_color(theme.text)
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .hover(|style| style.opacity(0.75))
                                .on_click(cx.listener(|page, _, _, cx| page.refresh(cx)))
                                .child("Try again"),
                        )
                    }),
            );
        }
        let query = self.search_input.read(cx).text().to_owned();
        let query_empty = query.trim().is_empty();
        let view = roster_view(&self.agents, &self.groups, &self.runs, &query);
        let view_empty = view.groups.is_empty() && view.team.is_empty();
        let now = Utc::now();
        if self.sessions_open {
            let mut session_rows = {
                let state = self.state.read(cx);
                state
                    .chats
                    .iter()
                    .filter(|chat| !chat.archived && chat.parent_chat_id.is_none())
                    .map(|chat| {
                        let preview = chat
                            .last_message_preview
                            .clone()
                            .or_else(|| chat.cwd.clone())
                            .unwrap_or_else(|| "No messages yet".to_owned());
                        let status =
                            state
                                .session_for(&chat.id)
                                .map(|session| match session.status {
                                    zeron_proto::SessionStatus::Working => "Working",
                                    zeron_proto::SessionStatus::AwaitingInput => "Needs you",
                                    zeron_proto::SessionStatus::Errored => "Failed",
                                    zeron_proto::SessionStatus::Idle => "Idle",
                                });
                        let detail = status
                            .map(|status| format!("{status} · {preview}"))
                            .unwrap_or(preview);
                        let when = chat
                            .last_message_at
                            .as_ref()
                            .map(|at| crate::state::format_time_ago(*at, now));
                        (
                            chat.id.clone(),
                            chat.title
                                .clone()
                                .unwrap_or_else(|| "New session".to_owned()),
                            detail,
                            when,
                            chat.last_message_at.clone().unwrap_or(chat.created_at),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            session_rows.sort_by(|a, b| b.4.cmp(&a.4));
            let query = query.trim().to_lowercase();
            let filtered = session_rows
                .into_iter()
                .filter(|(_, title, preview, _, _)| {
                    query.is_empty()
                        || title.to_lowercase().contains(&query)
                        || preview.to_lowercase().contains(&query)
                })
                .collect::<Vec<_>>();
            if filtered.is_empty() {
                root = root.child(
                    div()
                        .mt(px(18.0))
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(if query.is_empty() {
                            "Your sessions will appear here."
                        } else {
                            "No sessions match this search."
                        }),
                );
            }
            for (id, title, preview, when, _) in filtered {
                let session_avatar = div()
                    .size(px(40.0))
                    .flex_none()
                    .rounded_full()
                    .bg(theme.surface_card)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        crate::icons::icon(crate::icons::CHAT_ROUND_LINE)
                            .size(px(19.0))
                            .text_color(theme.text_muted),
                    )
                    .into_any_element();
                let click_id = id.clone();
                root = root.child(
                    roster_row(
                        SharedString::from(format!("session-{id}")),
                        SharedString::from(format!("Open session {title}")),
                        session_avatar,
                        title,
                        Some(preview),
                        when,
                        &theme,
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(CompanyAgentGroupsEvent::OpenConversation(click_id.clone()));
                    })),
                );
            }
        } else if self.creating {
            let selected_count = self.selected_agents.len();
            let can_create = selected_count > 0 && !self.busy;
            let title_focus = self.title_input.clone();
            root = root.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(16.0))
                            .py(px(10.0))
                            .rounded(px(Theme::BUBBLE_RADIUS))
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.surface_card)
                            .cursor(gpui::CursorStyle::IBeam)
                            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                                window.focus(&title_focus.focus_handle(cx), cx);
                            })
                            .child(self.title_input.clone()),
                    )
                    .child(
                        div()
                            .id("company-agent-group-create")
                            .role(gpui::Role::Button)
                            .aria_label("Create selected agent group")
                            .tab_index(if can_create { 0 } else { -1 })
                            .flex_none()
                            .px(px(18.0))
                            .py(px(11.0))
                            .rounded_full()
                            .bg(theme.text)
                            .text_color(theme.bg)
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .when(can_create, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|style| style.opacity(0.86))
                                    .on_click(cx.listener(|page, _, _, cx| page.create(cx)))
                            })
                            .when(!can_create, |button| button.opacity(0.4))
                            .child(SharedString::from(match (self.busy, selected_count) {
                                (true, _) => "Creating…".to_owned(),
                                (false, 0) => "Create".to_owned(),
                                (false, n) => format!("Create · {n}"),
                            })),
                    ),
            );
            let hint = if selected_count == 0 {
                "Pick up to eight agents. Each one gets every message as its own task.".to_owned()
            } else if self.title_input.read(cx).text().trim().is_empty() {
                format!(
                    "Will be named “{}”",
                    default_group_title(&self.agents, &self.selected_agents)
                )
            } else {
                format!("{selected_count} of 8 agents")
            };
            root = root.child(
                div()
                    .px(px(4.0))
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(hint)),
            );
            let query = query.trim().to_lowercase();
            let candidates = self
                .agents
                .iter()
                .filter(|agent| agent.status == "active")
                .filter(|agent| {
                    query.is_empty()
                        || agent.name.to_lowercase().contains(&query)
                        || agent_handle(&agent.name).contains(&query)
                        || agent
                            .title
                            .as_deref()
                            .is_some_and(|title| title.to_lowercase().contains(&query))
                })
                .collect::<Vec<_>>();
            if candidates.is_empty() {
                root = root.child(
                    div()
                        .mt(px(18.0))
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .child(if query.is_empty() {
                            "No active agents yet. Add one to the company roster first."
                        } else {
                            "No agents match this search."
                        }),
                );
            }
            for agent in candidates {
                let id = agent.agent_id.clone();
                let selected = self.selected_agents.contains(&id);
                let runtime = has_runtime(agent);
                let detail = if runtime {
                    agent
                        .title
                        .clone()
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or_else(|| agent_handle(&agent.name))
                } else {
                    "No runtime attached · won't reply in groups".to_owned()
                };
                let check = div()
                    .size(px(24.0))
                    .flex_none()
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(selected, |check| {
                        check.bg(theme.text).child(
                            crate::icons::icon(crate::icons::CHECK)
                                .size(px(14.0))
                                .text_color(theme.bg),
                        )
                    })
                    .when(!selected, |check| {
                        check.border_1().border_color(theme.border)
                    });
                root = root.child(
                    div()
                        .id(SharedString::from(format!("group-agent-{id}")))
                        .role(gpui::Role::Button)
                        .aria_label(SharedString::from(format!(
                            "{} {}",
                            if selected { "Remove" } else { "Add" },
                            agent.name
                        )))
                        .tab_index(0)
                        .cursor_pointer()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .px(px(8.0))
                        .py(px(8.0))
                        .rounded(px(12.0))
                        .hover(|row| row.bg(crate::theme::ink(0.04)))
                        .on_click(cx.listener(move |page, _, _, cx| {
                            if !page.selected_agents.remove(&id) {
                                if page.selected_agents.len() < 8 {
                                    page.selected_agents.insert(id.clone());
                                    page.status = None;
                                } else {
                                    page.status =
                                        Some("A group can have up to eight agents.".into());
                                }
                            }
                            cx.notify();
                        }))
                        .child(bot_avatar_element(&agent.name, 40.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(15.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .child(SharedString::from(agent.name.clone())),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(if runtime {
                                            theme.text_muted
                                        } else {
                                            theme.warning
                                        })
                                        .child(SharedString::from(detail)),
                                ),
                        )
                        .child(check),
                );
            }
        } else {
            if !view.active_now.is_empty() {
                root =
                    root.child(section_label("Active now", &theme)).child(
                        div().flex().flex_wrap().gap(px(16.0)).children(
                            view.active_now.iter().map(|agent| {
                                let id = agent.agent_id.clone();
                                let name = agent.name.clone();
                                div()
                                    .id(SharedString::from(format!("active-agent-{id}")))
                                    .role(gpui::Role::Button)
                                    .aria_label(SharedString::from(format!(
                                        "{name} is running now; open conversation"
                                    )))
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .w(px(72.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .relative()
                                            .child(bot_avatar_element(&name, 52.0))
                                            .child(
                                                div()
                                                    .absolute()
                                                    .right(px(-2.0))
                                                    .bottom(px(-2.0))
                                                    .size(px(12.0))
                                                    .rounded_full()
                                                    .border_2()
                                                    .border_color(theme.bg)
                                                    .bg(theme.busy),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .child(SharedString::from(name.clone())),
                                    )
                                    .on_click(cx.listener(move |page, _, _, cx| {
                                        page.open_agent(id.clone(), name.clone(), cx)
                                    }))
                            }),
                        ),
                    );
            }
            if !view.groups.is_empty() {
                root = root.child(section_label("Groups", &theme));
            }
            for group in view.groups {
                let id = group.group_id.clone();
                let count = group.members.len();
                let mut detail = match count {
                    0 => "Group conversation".to_owned(),
                    1 => "1 agent".to_owned(),
                    n => format!("{n} agents"),
                };
                if let Some(at) = group.active_at {
                    detail.push_str(" · ");
                    detail.push_str(&crate::state::format_time_ago(at, now));
                }
                root = root.child(
                    roster_row(
                        SharedString::from(format!("group-{id}")),
                        SharedString::from(format!("Open {}", group.title)),
                        member_stack(&group.members),
                        group.title,
                        Some(detail),
                        None,
                        &theme,
                    )
                    .on_click(cx.listener(move |page, _, _, cx| page.open(id.clone(), cx))),
                );
            }
            if self.groups.is_empty() && query_empty {
                root = root.child(section_label("Groups", &theme)).child(
                    div()
                        .id("company-agent-groups-empty-new")
                        .role(gpui::Role::Button)
                        .aria_label("Start a group")
                        .tab_index(0)
                        .cursor_pointer()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .px(px(8.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .hover(|row| row.bg(crate::theme::ink(0.04)))
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.creating = true;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .size(px(48.0))
                                .flex_none()
                                .rounded_full()
                                .border_1()
                                .border_color(theme.border)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    crate::icons::icon(crate::icons::PLUS)
                                        .size(px(20.0))
                                        .text_color(theme.text_muted),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .child("Start a group"),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_muted)
                                        .child("Message several agents at once."),
                                ),
                        ),
                );
            }
            if !view.team.is_empty() {
                root = root.child(section_label("Your team", &theme));
            }
            for agent in view.team {
                let id = agent.agent_id.clone();
                let name = agent.name.clone();
                let (preview, when) = match &agent.preview {
                    Some((title, at)) => {
                        (title.clone(), Some(crate::state::format_time_ago(*at, now)))
                    }
                    None => (
                        agent.title.clone().unwrap_or_else(|| agent.handle.clone()),
                        None,
                    ),
                };
                root = root.child(
                    roster_row(
                        SharedString::from(format!("team-agent-{id}")),
                        SharedString::from(format!("Open conversation with {name}")),
                        bot_avatar_element(&name, 48.0),
                        name.clone(),
                        Some(preview),
                        when,
                        &theme,
                    )
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.open_agent(id.clone(), name.clone(), cx)
                    })),
                );
            }
            if !query_empty && view_empty {
                root = root.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child("No agents or groups match this search."),
                );
            }
        }
        let input_focus = self.search_input.clone();
        let search = div()
            .w_full()
            .max_w(px(CHAT_COLUMN_MAX_WIDTH))
            .mx_auto()
            .flex()
            .items_center()
            .gap(px(12.0))
            .px(px(18.0))
            .py(px(10.0))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card.opacity(0.88))
            .child(
                crate::icons::icon(crate::icons::MAGNIFER)
                    .size(px(20.0))
                    .text_color(theme.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.search_input.clone())
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&input_focus.focus_handle(cx), cx);
                    }),
            );
        // No full-width band: the search pill floats centered on its own
        // background, capped to the chat column, just above the host's
        // Bots bottom bar.
        let footer = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .flex_col()
            .items_center()
            .px(px(16.0))
            .pb(px(BOTS_DOCK_CLEARANCE + 10.0))
            .child(search);
        shell.child(root).child(footer).into_any_element()
    }
}

pub(super) fn bots_nav_button(
    id: &'static str,
    label: &'static str,
    icon: &'static str,
    selected: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(gpui::Role::Button)
        .aria_label(label)
        .tab_index(0)
        .size(px(50.0))
        .flex_none()
        .rounded_full()
        .bg(if selected {
            theme.element_active
        } else {
            gpui::transparent_black()
        })
        .text_color(if selected {
            theme.text
        } else {
            theme.text_muted
        })
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|style| style.bg(theme.element_hover))
        .focus_visible(|style| style.bg(theme.element_hover))
        .child(if id == "bots-home-nav-bots" {
            bot_avatar_element("Hermes", 23.0)
        } else {
            crate::icons::icon(icon)
                .size(px(23.0))
                .text_color(if selected {
                    theme.text
                } else {
                    theme.text_muted
                })
                .into_any_element()
        })
}

/// Where one agent's group reply stands. A group turn is a task per agent; the
/// task state stands in until a run exists, then the run status takes over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplyPhase {
    /// The task exists but no run has picked it up.
    NotStarted,
    Working,
    /// The run or task stopped and needs a person (approval, block, handoff).
    NeedsYou,
    Done,
    Failed,
    Cancelled,
    Unknown,
}

fn reply_phase(status: &str) -> ReplyPhase {
    match status {
        "open" | "queued" | "pending" => ReplyPhase::NotStarted,
        "running" | "in_progress" | "active" | "settlement_pending" => ReplyPhase::Working,
        // `waiting` on a run is a terminal handoff, not a live wait.
        "waiting" | "waiting_admin" | "blocked" => ReplyPhase::NeedsYou,
        "success" | "succeeded" | "completed" | "done" => ReplyPhase::Done,
        "failed" | "error" | "identity_mismatch" => ReplyPhase::Failed,
        "cancelled" | "canceled" => ReplyPhase::Cancelled,
        _ => ReplyPhase::Unknown,
    }
}

/// One short line beside the agent's handle; `None` when the reply speaks for
/// itself. `age` is how long ago the human message was sent, so a turn nobody
/// picked up says how long it has been sitting.
fn reply_status_label(status: &str, has_reply: bool, age: Option<&str>) -> Option<String> {
    let label = match reply_phase(status) {
        ReplyPhase::NotStarted => match age {
            Some(age) if age != "now" => format!("Not picked up · {age}"),
            _ => "Not picked up yet".to_owned(),
        },
        ReplyPhase::Working if status == "settlement_pending" => "Finishing…".to_owned(),
        ReplyPhase::Working => "Working…".to_owned(),
        ReplyPhase::NeedsYou => match status {
            "waiting_admin" => "Waiting for approval".to_owned(),
            "blocked" => "Blocked".to_owned(),
            _ => "Stopped · needs you".to_owned(),
        },
        ReplyPhase::Done if has_reply => return None,
        ReplyPhase::Done => "Finished without a reply".to_owned(),
        ReplyPhase::Failed if status == "identity_mismatch" => {
            "Run belongs to a different agent".to_owned()
        }
        ReplyPhase::Failed => "Run failed".to_owned(),
        ReplyPhase::Cancelled => "Cancelled".to_owned(),
        ReplyPhase::Unknown => format!("Status: {status}"),
    };
    Some(label)
}

fn render_group_message(
    message: &Value,
    index: usize,
    now: DateTime<Utc>,
    theme: &Theme,
) -> AnyElement {
    let body = message.get("body").and_then(Value::as_str).unwrap_or("");
    let age = parse_time(message.get("createdAt").and_then(Value::as_str))
        .map(|at| crate::state::format_time_ago(at, now));
    let mut row = div()
        .id(("company-agent-group-turn", index))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0));
    if !body.trim().is_empty() {
        row = row.child(
            div().w_full().flex().justify_end().child(
                div()
                    .min_w_0()
                    .max_w(gpui::relative(0.82))
                    .bg(crate::theme::user_bubble_bg())
                    .rounded(px(Theme::BUBBLE_RADIUS))
                    .px(px(18.0))
                    .py(px(12.0))
                    .text_size(px(16.0))
                    .line_height(px(24.0))
                    .text_color(theme.text)
                    .child(SharedString::from(body.to_owned())),
            ),
        );
    }
    for (reply_index, reply) in message
        .get("replies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let name = reply
            .get("agentName")
            .and_then(Value::as_str)
            .unwrap_or("Agent");
        let status = reply
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("queued");
        let text = reply
            .get("reply")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty());
        let label = reply_status_label(status, text.is_some(), age.as_deref());
        let label_color = match reply_phase(status) {
            ReplyPhase::Working => theme.busy,
            ReplyPhase::NeedsYou => theme.warning,
            ReplyPhase::Failed => theme.danger,
            _ => theme.text_muted,
        };
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(bot_avatar_element(name, 24.0))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_family(theme.font_mono.clone())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(SharedString::from(agent_handle(name))),
            )
            .when_some(label, |header, label| {
                header.child(
                    div()
                        .text_size(px(13.0))
                        .text_color(label_color)
                        .child(SharedString::from(label)),
                )
            });
        let mut reply_row = div()
            .id(SharedString::from(format!(
                "company-agent-group-reply-{index}-{reply_index}"
            )))
            .w_full()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.0))
            .child(header);
        // Only a real reply gets a bubble; a pending agent is one quiet line.
        if let Some(text) = text {
            reply_row = reply_row.child(
                div()
                    .ml(px(34.0))
                    .max_w(gpui::relative(0.82))
                    .px(px(18.0))
                    .py(px(12.0))
                    .rounded(px(Theme::BUBBLE_RADIUS))
                    .bg(theme.surface_card)
                    .text_size(px(16.0))
                    .line_height(px(24.0))
                    .text_color(theme.text)
                    .child(SharedString::from(text.to_owned())),
            );
        }
        row = row.child(reply_row);
    }
    row.into_any_element()
}

/// Small uppercase section heading (Active now / Groups / Your team).
fn section_label(text: &'static str, theme: &Theme) -> gpui::Div {
    div()
        .pt(px(14.0))
        .pb(px(2.0))
        .px(px(8.0))
        .text_size(px(11.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text_muted)
        .child(SharedString::from(text.to_uppercase()))
}

/// A colored bot face used by the Bots and AgentChat surfaces.
pub(super) fn bot_avatar_element(name: &str, size: f32) -> AnyElement {
    const PALETTE: [u32; 8] = [
        0x9169e5, 0x5b8df0, 0xb9df60, 0x5bd2b2, 0xf0ce4d, 0xd975a1, 0x858b97, 0xe6d6b6,
    ];
    let normalized = name.to_ascii_lowercase();
    let fill = if normalized.contains("hermes")
        || normalized.contains("vera")
        || normalized.contains("agentchat")
        || normalized.contains("company os")
    {
        0x9169e5
    } else if normalized.contains("research") {
        0xf0ce4d
    } else if normalized.contains("marketing") {
        0x5bd2b2
    } else if normalized.contains("deployment") {
        0x858b97
    } else {
        PALETTE[((agent_hue(name) * PALETTE.len() as f32) as usize).min(PALETTE.len() - 1)]
    };
    let fill: gpui::Hsla = gpui::rgb(fill).into();
    let eye: gpui::Hsla = gpui::rgb(0x202020).into();
    let eye_width = (size * 0.11).max(1.0);
    let eye_height = (size * 0.19).max(1.0);
    let eye_top = size * 0.36;
    div()
        .size(px(size))
        .flex_none()
        .relative()
        .rounded_full()
        .border_1()
        .border_color(gpui::rgb(0x171717))
        .bg(fill)
        .child(
            div()
                .absolute()
                .left(px(size * 0.31))
                .top(px(eye_top))
                .w(px(eye_width))
                .h(px(eye_height))
                .rounded_full()
                .bg(eye),
        )
        .child(
            div()
                .absolute()
                .left(px(size * 0.58))
                .top(px(eye_top))
                .w(px(eye_width))
                .h(px(eye_height))
                .rounded_full()
                .bg(eye),
        )
        .into_any_element()
}

/// Up to four overlapping faces in the reference app's group-chat treatment.
fn bot_member_stack(members: &[String], size: f32) -> AnyElement {
    if members.is_empty() {
        return bot_avatar_element("Group", size);
    }
    if members.len() == 1 {
        return bot_avatar_element(&members[0], size);
    }

    let count = members.len().min(4);
    let face_size = if count == 2 { size * 0.67 } else { size * 0.62 };
    let positions = if count == 2 {
        vec![(0.0, size * 0.16), (size * 0.34, size * 0.16)]
    } else if count == 3 {
        vec![(0.0, 0.0), (size * 0.38, 0.0), (size * 0.19, size * 0.37)]
    } else {
        vec![
            (0.0, 0.0),
            (size * 0.38, 0.0),
            (size * 0.19, size * 0.37),
            (size * 0.57, size * 0.37),
        ]
    };
    let mut stack = div().size(px(size)).flex_none().relative();
    for (name, (left, top)) in members.iter().take(count).zip(positions) {
        stack = stack.child(
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .child(bot_avatar_element(name, face_size)),
        );
    }
    stack.into_any_element()
}

/// Group avatar for roster rows.
fn member_stack(members: &[String]) -> AnyElement {
    bot_member_stack(members, 48.0)
}

/// One roster row: avatar, title, muted detail line, optional trailing time,
/// and a chevron. Callers attach the click.
fn roster_row(
    id: SharedString,
    label: SharedString,
    avatar: AnyElement,
    title: String,
    detail: Option<String>,
    when: Option<String>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label)
        .tab_index(0)
        .cursor_pointer()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(12.0))
        .px(px(8.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .border_b_1()
        .border_color(theme.border.opacity(0.55))
        .hover(|row| row.bg(crate::theme::ink(0.04)))
        .child(avatar)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(16.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(SharedString::from(title)),
                        )
                        .when_some(when, |el, when| {
                            el.child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from(when)),
                            )
                        }),
                )
                .when_some(detail, |el, detail| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(detail)),
                    )
                }),
        )
        .child(div().flex_none().text_color(theme.text_muted).child("›"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, name: &str, status: &str) -> CompanyAgentProjection {
        CompanyAgentProjection {
            agent_id: id.into(),
            company_id: "c".into(),
            name: name.into(),
            role: "marketing".into(),
            title: None,
            briefing: None,
            reports_to: None,
            adapter_type: None,
            budget_monthly_cents: None,
            status: status.into(),
            sort_order: 0,
            skill_refs: Vec::new(),
        }
    }

    fn run(agent_id: &str, title: &str, status: &str, started_at: &str) -> WorkflowRunProjection {
        serde_json::from_value(json!({
            "runId": format!("run-{title}"),
            "taskId": null,
            "companyAgentId": agent_id,
            "title": title,
            "status": status,
            "terminal": status != "running",
            "provider": "omp",
            "backend": "local",
            "model": null,
            "externalSystem": "company_os",
            "summary": null,
            "startedAt": started_at,
            "finishedAt": null,
            "needsHuman": false,
        }))
        .expect("run fixture")
    }

    fn roster() -> Vec<CompanyAgentProjection> {
        vec![
            agent("a-1", "Hermes", "active"),
            agent("a-2", "CEO of RPL.gg", "active"),
            agent("a-3", "Retired Bot", "paused"),
        ]
    }

    #[test]
    fn handles_are_lowercase_slugs() {
        assert_eq!(agent_handle("CEO of RPL.gg"), "@ceo-of-rpl-gg");
        assert_eq!(agent_handle("  Hermes "), "@hermes");
        assert_eq!(agent_handle("--x--"), "@x");
    }

    #[test]
    fn active_now_lists_only_agents_with_a_run_in_progress() {
        let runs = [
            run(
                "a-2",
                "Draft launch post",
                "running",
                "2026-10-03T12:00:00Z",
            ),
            run("a-1", "Weekly report", "succeeded", "2026-10-03T11:00:00Z"),
            run("a-3", "Old job", "running", "2026-10-03T10:00:00Z"),
        ];
        let view = roster_view(&roster(), &[], &runs, "");
        let active = view
            .active_now
            .iter()
            .map(|agent| agent.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            active,
            ["CEO of RPL.gg"],
            "finished runs and inactive agents are not present"
        );
        assert_eq!(view.team.len(), 2, "the team is every active agent");
        let hermes = view.team.iter().find(|a| a.agent_id == "a-1").unwrap();
        assert_eq!(
            hermes.preview.as_ref().map(|(title, _)| title.as_str()),
            Some("Weekly report"),
            "the preview is the agent's latest attributed run"
        );
    }

    #[test]
    fn groups_sort_by_latest_activity_and_search_matches_members() {
        let groups = [
            json!({"groupId": "g-old", "title": "hello",
                   "createdAt": "2026-10-03T09:00:00Z",
                   "agents": [{"agentId": "a-1", "agentName": "Hermes"}]}),
            json!({"groupId": "g-new", "title": "Launch",
                   "createdAt": "2026-10-01T09:00:00Z",
                   "lastActivityAt": "2026-10-03T12:00:00Z",
                   "agents": [{"agentId": "a-1", "agentName": "Hermes"},
                              {"agentId": "a-2", "agentName": "CEO of RPL.gg"}]}),
        ];
        let view = roster_view(&roster(), &groups, &[], "");
        let order = view
            .groups
            .iter()
            .map(|group| group.group_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            ["g-new", "g-old"],
            "last activity beats creation time"
        );
        assert_eq!(view.groups[0].members.len(), 2);

        let searched = roster_view(&roster(), &groups, &[], "@ceo");
        assert_eq!(searched.groups.len(), 1, "@handle search matches members");
        assert_eq!(searched.team.len(), 1);
        assert_eq!(searched.team[0].agent_id, "a-2");

        let none = roster_view(&roster(), &groups, &[], "zzz");
        assert!(none.groups.is_empty() && none.team.is_empty());
    }

    #[test]
    fn a_bot_chat_names_the_bot_in_its_first_message() {
        let mut bot = agent("a-1", "Marketing Manager", "active");
        bot.title = Some("Head of growth".into());
        bot.briefing = Some("Plans launches.".into());
        let seed = BotChatSeed::from_agent(&bot);
        assert_eq!(seed.handle, "@marketing-manager");
        assert_eq!(
            seed.fold_into("hi"),
            "You are Marketing Manager (@marketing-manager), Head of growth, a Company OS bot, \
             in a 1:1 chat.\nPlans launches.\n\nhi"
        );

        let bare = BotChatSeed::from_agent(&agent("a-2", "Hermes", "active"));
        assert_eq!(
            bare.fold_into("hi"),
            "You are Hermes (@hermes), a Company OS bot, in a 1:1 chat.\n\nhi",
            "blank title and briefing add nothing"
        );
    }

    #[test]
    fn a_group_task_no_run_picked_up_says_so_instead_of_working() {
        // An `open` task with no run used to fall through to "WAITING" and a
        // "Working on it…" bubble, however long it had been sitting.
        assert_eq!(reply_phase("open"), ReplyPhase::NotStarted);
        assert_eq!(
            reply_status_label("open", false, Some("2d")).as_deref(),
            Some("Not picked up · 2d")
        );
        assert_eq!(
            reply_status_label("open", false, Some("now")).as_deref(),
            Some("Not picked up yet")
        );
    }

    #[test]
    fn reply_labels_follow_the_run_and_stay_quiet_on_a_real_reply() {
        assert_eq!(
            reply_status_label("running", false, None).as_deref(),
            Some("Working…")
        );
        assert_eq!(
            reply_status_label("waiting", false, None).as_deref(),
            Some("Stopped · needs you"),
            "a run in `waiting` is a terminal handoff, not live work"
        );
        assert_eq!(reply_status_label("success", true, None), None);
        assert_eq!(
            reply_status_label("success", false, None).as_deref(),
            Some("Finished without a reply")
        );
        assert_eq!(
            reply_status_label("mystery", false, None).as_deref(),
            Some("Status: mystery")
        );
    }

    #[test]
    fn a_room_warns_about_agents_that_have_no_runtime() {
        let mut builder = agent("a-1", "agt_builder", "active");
        builder.adapter_type = None;
        let mut vera = agent("a-2", "vera", "active");
        vera.adapter_type = Some("paperclip/v1".into());
        assert!(!has_runtime(&builder));
        assert!(has_runtime(&vera));
        assert_eq!(no_runtime_notice(&[], 2), None);
        assert_eq!(
            no_runtime_notice(&["agt_builder".into()], 2).as_deref(),
            Some("agt_builder has no runtime attached and won't reply.")
        );
        assert_eq!(
            no_runtime_notice(&["agt_builder".into(), "vera".into()], 2).as_deref(),
            Some("None of these agents has a runtime attached, so nobody will reply here.")
        );
    }

    #[test]
    fn a_group_room_401_reads_as_a_sentence() {
        assert_eq!(
            group_room_error(
                "Company OS returned HTTP 401: invalid, expired, revoked, inactive, or ambiguous \
                 principal token"
                    .into()
            ),
            GROUP_ROOM_NEEDS_AGENT_TOKEN
        );
        assert_eq!(
            group_room_error("Company OS returned HTTP 500".into()),
            "Company OS returned HTTP 500"
        );
    }

    #[test]
    fn an_untitled_group_is_named_after_its_members_in_roster_order() {
        let agents = [
            agent("a-1", "Hermes", "active"),
            agent("a-2", "marketing-manager", "active"),
            agent("a-3", "CEO of RPL.gg", "active"),
        ];
        let selected = HashSet::from(["a-3".to_owned(), "a-1".to_owned()]);
        assert_eq!(
            default_group_title(&agents, &selected),
            "Hermes, CEO of RPL.gg",
            "only selected members, in roster order"
        );
        assert_eq!(default_group_title(&agents, &HashSet::new()), "Group");
    }

    #[test]
    fn a_long_default_title_fits_the_engine_limit() {
        let agents = (0..8)
            .map(|i| {
                agent(
                    &format!("a-{i}"),
                    &format!("deployment-engineer-{i}"),
                    "active",
                )
            })
            .collect::<Vec<_>>();
        let selected = agents.iter().map(|a| a.agent_id.clone()).collect();
        let title = default_group_title(&agents, &selected);
        assert_eq!(title.chars().count(), GROUP_TITLE_LIMIT, "{title}");
        assert!(title.ends_with('…'), "{title}");
        assert!(title.starts_with("deployment-engineer-0, deployment-engineer-1"));
    }
}
