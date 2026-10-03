//! Zeron group rooms. Each visible agent reply comes from a Company OS task
//! run whose stored company_agent_id matches that room member.

use super::*;

use std::collections::HashSet;

use gpui::{Context, Entity, Render, SharedString, Subscription, Task, Window, div, px};
use serde_json::{Value, json};
use zeron_rpc::methods;

pub struct CompanyAgentGroupsPage {
    state: Entity<AppState>,
    title_input: Entity<ComposerInput>,
    message_input: Entity<ComposerInput>,
    agents: Vec<CompanyAgentProjection>,
    groups: Vec<Value>,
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
    _submit: Subscription,
}

impl CompanyAgentGroupsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| ComposerInput::new("Name this group…", cx));
        let message_input = cx.new(|cx| ComposerInput::new("Message the selected agents…", cx));
        let title_observation = cx.observe(&title_input, |_, _, cx| cx.notify());
        let message_observation = cx.observe(&message_input, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&message_input, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.send(cx);
            }
        });
        Self {
            state,
            title_input,
            message_input,
            agents: Vec::new(),
            groups: Vec::new(),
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
                Ok::<_, String>((agents, groups))
            }
            .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok((agents, groups)) => {
                        page.agents = agents;
                        page.groups = groups;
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
        let title = self.title_input.read(cx).text().trim().to_owned();
        if title.is_empty() || self.selected_agents.is_empty() || self.busy {
            return;
        }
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
                        .child("Agent groups"),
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
        for group in &self.groups {
            let Some(id) = group.get("groupId").and_then(Value::as_str) else {
                continue;
            };
            let id = id.to_owned();
            let title = group
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Group")
                .to_owned();
            let created = group
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map(|at| {
                    at.with_timezone(&Local)
                        .format("%b %-d, %-I:%M %p")
                        .to_string()
                });
            let detail = created
                .map(|created| format!("Group conversation · created {created}"))
                .unwrap_or_else(|| "Group conversation".to_owned());
            root = root.child(
                div()
                    .id(SharedString::from(format!("group-{id}")))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(format!("Open {title}")))
                    .tab_index(0)
                    .cursor_pointer()
                    .p(px(11.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .on_click(cx.listener(move |page, _, _, cx| page.open(id.clone(), cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(SharedString::from(title)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme.text_muted)
                                            .child(SharedString::from(detail)),
                                    ),
                            )
                            .child(div().text_color(theme.text_muted).child("›")),
                    ),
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
        root.into_any_element()
    }
}
