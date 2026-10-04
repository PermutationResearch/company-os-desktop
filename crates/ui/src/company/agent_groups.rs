//! Zeron group rooms. Each visible agent reply comes from a Company OS task
//! run whose stored company_agent_id matches that room member.

use super::*;

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use company_os_viewport::{
    COMPANY_WORKFLOW_DASHBOARD_SCHEMA, CompanyWorkflowDashboardProjection, WorkflowRunProjection,
};
use gpui::{Context, Entity, Render, SharedString, Subscription, Task, Window, div, px};
use serde_json::{Value, json};
use zeron_rpc::methods;

use crate::workflow_story::run_title;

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

fn parse_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn run_in_progress(run: &WorkflowRunProjection) -> bool {
    !run.terminal && matches!(run.status.as_str(), "running" | "in_progress" | "active")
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

/// The existing one-agent room for `agent_id`, if any: the direct
/// conversation a team row opens instead of minting a duplicate room.
fn direct_room(groups: &[Value], agent_id: &str) -> Option<String> {
    groups.iter().find_map(|group| {
        let agents = group.get("agents")?.as_array()?;
        (agents.len() == 1 && agents[0].get("agentId")?.as_str()? == agent_id)
            .then(|| group.get("groupId")?.as_str().map(str::to_owned))
            .flatten()
    })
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
    title_input: Entity<ComposerInput>,
    message_input: Entity<ComposerInput>,
    search_input: Entity<ComposerInput>,
    agents: Vec<CompanyAgentProjection>,
    groups: Vec<Value>,
    runs: Vec<WorkflowRunProjection>,
    selected_agents: HashSet<String>,
    current_id: Option<String>,
    current: Option<Value>,
    creating: bool,
    busy: bool,
    status: Option<SharedString>,
    pending_send: Option<(String, String, String)>,
    request: Option<Task<()>>,
    poll: Option<Task<()>>,
    _title_observation: Subscription,
    _message_observation: Subscription,
    _search_observation: Subscription,
    _submit: Subscription,
}

impl CompanyAgentGroupsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| ComposerInput::new("Name this group (optional)…", cx));
        let message_input = cx.new(|cx| ComposerInput::new("Message the selected agents…", cx));
        let title_observation = cx.observe(&title_input, |_, _, cx| cx.notify());
        let message_observation = cx.observe(&message_input, |_, _, cx| cx.notify());
        let search_input = cx.new(|cx| ComposerInput::new("Search bots or @handles", cx));
        let search_observation = cx.observe(&search_input, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&message_input, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.send(cx);
            }
        });
        Self {
            state,
            title_input,
            message_input,
            search_input,
            agents: Vec::new(),
            groups: Vec::new(),
            runs: Vec::new(),
            selected_agents: HashSet::new(),
            current_id: None,
            current: None,
            creating: false,
            busy: false,
            status: None,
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
                let groups = client
                    .call(methods::LIST_COMPANY_AGENT_GROUPS, json!({}))
                    .await
                    .map_err(|error| error.to_string())?
                    .get("groups")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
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
                        page.agents = agents;
                        page.groups = groups;
                        page.runs = runs;
                        page.status = None;
                    }
                    Err(error) => page.status = Some(error.into()),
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
        self.status = Some("Creating the group…".into());
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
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
                match result {
                    Ok((group_id, groups, room)) => {
                        page.groups = groups;
                        page.current_id = Some(group_id);
                        page.current = Some(room);
                        page.creating = false;
                        page.selected_agents.clear();
                        page.title_input
                            .update(cx, |input, cx| input.set_text("", cx));
                        page.status = Some(
                            "Group created. Each message queues a separate governed run per agent."
                                .into(),
                        );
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

    fn open(&mut self, group_id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.current_id = Some(group_id.clone());
        self.current = None;
        self.creating = false;
        self.poll = None;
        self.status = Some("Loading group…".into());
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

    /// A roster agent was chosen: open its existing one-agent room, or start
    /// a new room with just that agent selected. Creating stays an explicit
    /// "Create group" step — choosing an agent never writes on its own.
    fn open_agent(&mut self, agent_id: String, name: String, cx: &mut Context<Self>) {
        if let Some(group_id) = direct_room(&self.groups, &agent_id) {
            self.open(group_id, cx);
            return;
        }
        if self.busy {
            return;
        }
        self.creating = true;
        self.selected_agents.clear();
        self.selected_agents.insert(agent_id);
        self.title_input
            .update(cx, |input, cx| input.set_text(&name, cx));
        self.status =
            Some("No conversation with this agent yet. Create the group to start one.".into());
        cx.notify();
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
                                page.status = Some(format!("Group refresh failed: {error}").into());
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
        self.status = Some("Queuing the agents' governed runs…".into());
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                client.call(methods::SEND_COMPANY_AGENT_GROUP_TURN,
                    json!({"groupId":group_id,"content":content,
                           "idempotencyKey":idempotency_key})).await
                    .map_err(|error| error.to_string())?;
                client.call(methods::READ_COMPANY_AGENT_GROUP,
                    json!({"groupId":group_id})).await.map_err(|error| error.to_string())
            }.await;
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
                        page.message_input.update(cx, |input, cx| input.set_text("", cx));
                        page.status = Some("Each agent has its own queued task. Replies appear as their runs finish.".into());
                    }
                    Err(error) => page.status = Some(error.into()),
                }
                cx.notify();
            }).ok();
        }));
        cx.notify();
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
        let mut root = div()
            .id("company-agent-groups")
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .min_w_0();
        root = root.child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Bots"),
                )
                .child(
                    div()
                        .id("company-agent-groups-refresh")
                        .role(gpui::Role::Button)
                        .aria_label("Refresh agent groups")
                        .tab_index(0)
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(theme.accent)
                        .on_click(cx.listener(|page, _, _, cx| page.refresh(cx)))
                        .child("Refresh"),
                ),
        );
        if let Some(status) = self.status.clone() {
            root = root.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(status),
            );
        }
        if let Some(room) = &self.current {
            let title = room.get("title").and_then(Value::as_str).unwrap_or("Group");
            root = root.child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(title.to_owned())),
                    )
                    .child(
                        div()
                            .id("company-agent-groups-back")
                            .role(gpui::Role::Button)
                            .aria_label("Back to agent groups")
                            .tab_index(0)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(theme.accent)
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.current = None;
                                page.current_id = None;
                                page.poll = None;
                                cx.notify();
                            }))
                            .child("All groups"),
                    ),
            );
            if let Some(members) = room.get("members").and_then(Value::as_array) {
                let names = members
                    .iter()
                    .filter(|member| {
                        member.get("principal_kind").and_then(Value::as_str)
                            == Some("company_agent")
                    })
                    .filter_map(|member| member.get("agentName").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(" · ");
                root = root.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(names)),
                );
            }
            for (index, message) in room
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let sender = message
                    .get("sender")
                    .and_then(Value::as_str)
                    .unwrap_or("Human");
                let body = message.get("body").and_then(Value::as_str).unwrap_or("");
                let at = message
                    .get("createdAt")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut row = div()
                    .id(("company-agent-group-turn", index))
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(format!("{sender} · {at}"))),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .child(SharedString::from(body.to_owned())),
                    );
                for reply in message
                    .get("replies")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let name = reply
                        .get("agentName")
                        .and_then(Value::as_str)
                        .unwrap_or("Agent");
                    let status = reply
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("queued");
                    let summary = reply
                        .get("reply")
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty());
                    let run = reply
                        .get("runId")
                        .and_then(Value::as_str)
                        .unwrap_or("Pending");
                    let receipt = reply
                        .get("receiptId")
                        .and_then(Value::as_str)
                        .unwrap_or("Pending");
                    let finished = reply
                        .get("finishedAt")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    row = row.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .border_t_1()
                            .border_color(theme.border)
                            .pt(px(8.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.accent)
                                    .child(SharedString::from(format!(
                                        "{name} · {status} · {finished}"
                                    ))),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_muted)
                                    .child(if summary.is_some() && status == "success" {
                                        "Agent output"
                                    } else if summary.is_some() {
                                        "Run summary"
                                    } else {
                                        "Awaiting this agent's run"
                                    }),
                            )
                            .when_some(summary, |row, summary| {
                                row.child(
                                    div()
                                        .text_size(px(13.0))
                                        .child(SharedString::from(summary.to_owned())),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(format!(
                                        "Run {run} · Receipt {receipt}"
                                    ))),
                            ),
                    );
                }
                root = root.child(row);
            }
            root = root
                .child(
                    div()
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(8.0))
                        .p(px(10.0))
                        .child(self.message_input.clone()),
                )
                .child(
                    div()
                        .id("company-agent-group-send")
                        .role(gpui::Role::Button)
                        .aria_label("Send to agent group")
                        .tab_index(if self.busy { -1 } else { 0 })
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(7.0))
                        .bg(theme.solid)
                        .text_color(theme.on_solid)
                        .cursor_pointer()
                        .on_click(cx.listener(|page, _, _, cx| page.send(cx)))
                        .child(if self.busy {
                            "Queuing…"
                        } else {
                            "Send to agents"
                        }),
                );
            return root.into_any_element();
        }
        let query = self.search_input.read(cx).text().to_owned();
        let query_empty = query.trim().is_empty();
        let view = roster_view(&self.agents, &self.groups, &self.runs, &query);
        let view_empty = view.groups.is_empty() && view.team.is_empty();
        let now = Utc::now();
        root = root.child(
            div()
                .border_1()
                .border_color(theme.border)
                .rounded(px(18.0))
                .px(px(12.0))
                .py(px(6.0))
                .child(self.search_input.clone()),
        );
        if !view.active_now.is_empty() {
            root = root.child(section_label("Active now", &theme)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(16.0))
                    .children(view.active_now.iter().map(|agent| {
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
                                div().relative().child(avatar_element(&name, 48.0)).child(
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
                                    .text_size(px(11.0))
                                    .child(SharedString::from(name.clone())),
                            )
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.open_agent(id.clone(), name.clone(), cx)
                            }))
                    })),
            );
        }
        root = root.child(
            div()
                .id("company-agent-group-new")
                .role(gpui::Role::Button)
                .aria_label("Create agent group")
                .tab_index(0)
                .cursor_pointer()
                .text_color(theme.accent)
                .on_click(cx.listener(|page, _, _, cx| {
                    page.creating = !page.creating;
                    cx.notify();
                }))
                .child(if self.creating {
                    "Cancel new group"
                } else {
                    "+ New group"
                }),
        );
        if self.creating {
            root = root.child(
                div()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(8.0))
                    .p(px(10.0))
                    .child(self.title_input.clone()),
            );
            for agent in self.agents.iter().filter(|agent| agent.status == "active") {
                let id = agent.agent_id.clone();
                let selected = self.selected_agents.contains(&id);
                let label = format!(
                    "{} {} · {}",
                    if selected { "✓" } else { "+" },
                    agent.name,
                    agent.role
                );
                root = root.child(
                    div()
                        .id(SharedString::from(format!("group-agent-{id}")))
                        .role(gpui::Role::Button)
                        .aria_label(SharedString::from(label.clone()))
                        .tab_index(0)
                        .cursor_pointer()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if selected { theme.accent } else { theme.border })
                        .on_click(cx.listener(move |page, _, _, cx| {
                            if !page.selected_agents.remove(&id) {
                                if page.selected_agents.len() < 8 {
                                    page.selected_agents.insert(id.clone());
                                } else {
                                    page.status =
                                        Some("A group can contain up to eight agents.".into());
                                }
                            }
                            cx.notify();
                        }))
                        .child(SharedString::from(label)),
                );
            }
            root = root.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "{} of 8 agents selected",
                        self.selected_agents.len()
                    ))),
            );
            if !self.selected_agents.is_empty()
                && self.title_input.read(cx).text().trim().is_empty()
            {
                root = root.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format!(
                            "Will be named “{}”",
                            default_group_title(&self.agents, &self.selected_agents)
                        ))),
                );
            }
            if !self.agents.iter().any(|agent| agent.status == "active") {
                root = root.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                    .child("No active agents are available. Add an agent to the company roster first."));
            }
            root = root.child(
                div()
                    .id("company-agent-group-create")
                    .role(gpui::Role::Button)
                    .aria_label("Create selected agent group")
                    .tab_index(if self.busy || self.selected_agents.is_empty() {
                        -1
                    } else {
                        0
                    })
                    .cursor_pointer()
                    .text_color(theme.accent)
                    .on_click(cx.listener(|page, _, _, cx| page.create(cx)))
                    .child(if self.busy {
                        "Creating…"
                    } else {
                        "Create group"
                    }),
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
        if self.groups.is_empty() && !self.creating {
            root = root.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No groups yet. Create one and choose the agents who should respond."),
            );
        }
        if !view.team.is_empty() {
            root = root.child(section_label("Your team", &theme));
        }
        for agent in view.team {
            let id = agent.agent_id.clone();
            let name = agent.name.clone();
            let (preview, when) = match &agent.preview {
                Some((title, at)) => (title.clone(), Some(crate::state::format_time_ago(*at, now))),
                None => (
                    agent
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("{} · no runs yet", agent.handle)),
                    None,
                ),
            };
            root =
                root.child(
                    roster_row(
                        SharedString::from(format!("team-agent-{id}")),
                        SharedString::from(format!("Open conversation with {name}")),
                        avatar_element(&name, 36.0),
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
        root.into_any_element()
    }
}

/// Uppercase, letter-spaced section heading (Active now / Groups / Your team).
fn section_label(text: &'static str, theme: &Theme) -> gpui::Div {
    div()
        .pt(px(8.0))
        .text_size(px(10.0))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.text_muted)
        .child(SharedString::from(text.to_uppercase()))
}

/// Up to four member avatars in a 2×2 tile, like a group chat icon.
fn member_stack(members: &[String]) -> AnyElement {
    if members.is_empty() {
        return avatar_element("Group", 36.0);
    }
    if members.len() == 1 {
        return avatar_element(&members[0], 36.0);
    }
    div()
        .size(px(36.0))
        .flex_none()
        .flex()
        .flex_wrap()
        .content_center()
        .justify_center()
        .gap(px(2.0))
        .children(
            members
                .iter()
                .take(4)
                .map(|name| avatar_element(name, 17.0)),
        )
        .into_any_element()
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
        .py(px(8.0))
        .rounded(px(8.0))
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
                                .text_size(px(13.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(SharedString::from(title)),
                        )
                        .when_some(when, |el, when| {
                            el.child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.0))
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
                            .text_size(px(11.0))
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
    fn a_team_row_reuses_only_a_one_agent_room() {
        let groups = [
            json!({"groupId": "pair", "agents": [{"agentId": "a-1"}, {"agentId": "a-2"}]}),
            json!({"groupId": "solo", "agents": [{"agentId": "a-1"}]}),
        ];
        assert_eq!(direct_room(&groups, "a-1").as_deref(), Some("solo"));
        assert_eq!(direct_room(&groups, "a-2"), None);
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
