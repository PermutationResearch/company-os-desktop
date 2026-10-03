//! Native, tenant-bound Company OS AgentChat.
//!
//! This is deliberately separate from Zeron's local harness composer. Every
//! message below crosses the authenticated Company OS broker, receives a
//! server-owned durable thread id, and obtains its answer from the Company OS
//! AgentChat runtime. The renderer never receives credentials or skill bodies.

use super::*;

use gpui::{
    Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use serde_json::{Value, json};
use zeron_rpc::methods;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkillMode {
    Off,
    Recommend,
    AutoLoad,
}

impl SkillMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Recommend => "recommend",
            Self::AutoLoad => "auto_load",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Recommend => "Suggest",
            Self::AutoLoad => "Auto-load on clear fit",
        }
    }
}

#[derive(Clone)]
struct Turn {
    prompt: String,
    reply: Option<String>,
    error: Option<String>,
    skill: Option<String>,
}

/// The general-purpose Company AgentChat surface. It intentionally owns no
/// second task store: conversation continuity is the thread returned by
/// Company OS and the transcript is only the current native projection.
pub struct CompanyAgentChatPage {
    state: Entity<AppState>,
    input: Entity<ComposerInput>,
    thread_id: Option<String>,
    turns: Vec<Turn>,
    mode: SkillMode,
    show_modes: bool,
    sending: bool,
    status: Option<SharedString>,
    request: Option<Task<()>>,
    groups_open: bool,
    groups_page: Entity<super::agent_groups::CompanyAgentGroupsPage>,
    _input: Subscription,
    _submit: Subscription,
}

impl CompanyAgentChatPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let groups_state = state.clone();
        let groups_page =
            cx.new(|cx| super::agent_groups::CompanyAgentGroupsPage::new(groups_state, cx));
        let input = cx.new(|cx| {
            ComposerInput::new(
                "Ask Company OS to plan, investigate, or carry work forward…",
                cx,
            )
        });
        let input_observation = cx.observe(&input, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&input, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.send(cx);
            }
        });
        Self {
            state,
            input,
            thread_id: None,
            turns: Vec::new(),
            mode: SkillMode::Recommend,
            show_modes: false,
            sending: false,
            status: None,
            request: None,
            groups_open: false,
            groups_page,
            _input: input_observation,
            _submit: submit,
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let prompt = self.input.read(cx).text().trim().to_owned();
        if prompt.is_empty() {
            self.status = Some("Write a request before sending it to Company OS.".into());
            cx.notify();
            return;
        }
        if self.sending {
            self.status = Some("A Company OS reply is already in progress.".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Connecting to the Company OS engine…".into());
            cx.notify();
            return;
        };

        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.sending = true;
        self.status = Some("Company OS is preparing the governed turn…".into());
        self.turns.push(Turn {
            prompt: prompt.clone(),
            reply: None,
            error: None,
            skill: None,
        });
        let thread_id = self.thread_id.clone();
        let mode = self.mode;
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                let queued = client
                    .call(
                        methods::ENQUEUE_COMPANY_CHAT,
                        json!({
                            "threadId": thread_id,
                            "inputKind": "user",
                            "content": prompt,
                            "idempotencyKey": uuid::Uuid::new_v4().to_string(),
                        }),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                let thread_id = queued
                    .get("threadId")
                    .and_then(Value::as_str)
                    .filter(|value| uuid::Uuid::parse_str(value).is_ok())
                    .ok_or_else(|| "Company OS returned an invalid AgentChat thread.".to_owned())?
                    .to_owned();
                let obtained = client
                    .call(
                        methods::OBTAIN_COMPANY_CHAT,
                        json!({ "threadId": thread_id, "skillSelectionMode": mode.as_str() }),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                let reply = obtained
                    .get("reply")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| "Company OS returned no AgentChat reply.".to_owned())?
                    .to_owned();
                let skill = obtained
                    .pointer("/skillSelection/selectedSkill/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                Ok::<_, String>((thread_id, reply, skill))
            }
            .await;
            this.update(cx, |page, cx| {
                page.sending = false;
                match result {
                    Ok((thread_id, reply, skill)) => {
                        page.thread_id = Some(thread_id);
                        if let Some(turn) = page.turns.last_mut() {
                            turn.reply = Some(reply);
                            turn.skill = skill.clone();
                        }
                        page.status = Some(match skill {
                            Some(name) if mode == SkillMode::AutoLoad => {
                                format!("Company OS applied verified guidance from {name}.").into()
                            }
                            Some(name) => {
                                format!("Company OS suggested {name} for this turn.").into()
                            }
                            None => "Company OS completed the turn without a skill recommendation."
                                .into(),
                        });
                    }
                    Err(error) => {
                        let guidance = if error.contains("No Company model is adopted")
                            || error.contains("host_model_authority_missing")
                        {
                            "Connect a provider, complete the Company model parity check, and adopt an eligible Company model in guided setup before using AgentChat."
                        } else if error.contains("delegation required for company_os:tools") {
                            "A Company owner/admin must grant this verified membership an expiring company_os:tools delegation before AgentChat can work."
                        } else {
                            "The request was not completed. You can resend it safely."
                        };
                        if let Some(turn) = page.turns.last_mut() {
                            turn.error = Some(if error.contains("No Company model is adopted")
                                || error.contains("host_model_authority_missing")
                                || error.contains("delegation required for company_os:tools")
                            {
                                guidance.to_owned()
                            } else {
                                error.clone()
                            });
                        }
                        page.status = Some(SharedString::from(guidance));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            self.status =
                Some("Wait for the current governed turn before starting another thread.".into());
        } else {
            self.thread_id = None;
            self.turns.clear();
            self.status = Some("Next message starts a new durable Company OS thread.".into());
        }
        cx.notify();
    }

    fn set_mode(&mut self, mode: SkillMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.show_modes = false;
        self.status = Some(match mode {
            SkillMode::Off => "Company Skill selection is off for the next turn.".into(),
            SkillMode::Recommend => "Company OS will suggest one trusted skill when useful.".into(),
            SkillMode::AutoLoad => {
                "Company OS may load only a verified trusted skill for the next turn.".into()
            }
        });
        cx.notify();
    }

    fn show_groups(&mut self, cx: &mut Context<Self>) {
        self.groups_open = true;
        self.groups_page.update(cx, |page, cx| {
            page.refresh(cx);
            page.resume(cx);
        });
        cx.notify();
    }

    fn turn_row(turn: &Turn, index: usize, theme: &Theme) -> impl gpui::IntoElement {
        let mut row = div()
            .id(("company-agent-chat-turn", index))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_size(px(10.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted)
                    .child("YOU"),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .child(SharedString::from(turn.prompt.clone())),
            );
        if let Some(reply) = &turn.reply {
            row = row
                .border_t_1()
                .border_color(theme.border)
                .pt(px(10.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.accent)
                        .child("COMPANY OS"),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .child(SharedString::from(reply.clone())),
                );
        }
        if let Some(skill) = &turn.skill {
            row = row.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "Trusted skill suggestion: {skill}"
                    ))),
            );
        }
        if let Some(error) = &turn.error {
            row = row.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.danger)
                    .child(SharedString::from(error.clone())),
            );
        }
        row
    }
}

impl Render for CompanyAgentChatPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        if self.groups_open {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .id("company-agent-chat-single")
                        .role(gpui::Role::Button)
                        .aria_label("Open single Company AgentChat")
                        .tab_index(0)
                        .cursor_pointer()
                        .text_color(theme.accent)
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.groups_open = false;
                            page.groups_page.update(cx, |groups, _| groups.pause());
                            cx.notify();
                        }))
                        .child("← Single chat"),
                )
                .child(self.groups_page.clone())
                .into_any_element();
        }
        let mode_copy = self.mode;
        let routing = match mode_copy {
            SkillMode::Off => "Skill routing off",
            SkillMode::Recommend => "Trusted skill suggestions on",
            SkillMode::AutoLoad => "Verified guidance on clear fit",
        };
        div()
            .id("company-agent-chat")
            .flex()
            .flex_col()
            .gap(px(14.0))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(16.0))
                    .child(div().flex().flex_col().gap(px(4.0))
                        .child(div().text_size(px(18.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Company AgentChat"))
                        .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Open JEV ranks trusted skills and can abstain; AgentChat handles the request. Terminal outcomes are preliminary evidence; routing changes require verification.")))
                    .child(div().id("company-agent-chat-new").role(gpui::Role::Button).aria_label("Start new Company AgentChat conversation").tab_index(0)
                        .px(px(10.0)).py(px(6.0)).rounded(px(6.0)).border_1().border_color(theme.border).text_size(px(11.0)).cursor_pointer()
                        .on_click(cx.listener(|page, _, _, cx| page.new_conversation(cx))).child("New conversation")),
            )
            .child(div().id("company-agent-chat-groups").role(gpui::Role::Button)
                .aria_label("Open agent groups").tab_index(0).cursor_pointer()
                .text_color(theme.accent)
                .on_click(cx.listener(|page, _, _, cx| page.show_groups(cx)))
                .child("Agent groups →"))
            .child(
                div().flex().flex_col().gap(px(6.0)).p(px(10.0)).rounded(px(8.0)).bg(theme.element_hover)
                    .child(div().flex().items_center().gap(px(8.0))
                        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(if mode_copy == SkillMode::AutoLoad { theme.success } else { theme.solid }))
                        .child(div().flex_1().text_size(px(11.0)).text_color(theme.text_muted).child(routing))
                        .child(div().id("company-agent-chat-routing-change").role(gpui::Role::Button).aria_label("Change Company Skill routing").tab_index(0).text_size(px(11.0)).text_color(theme.accent).cursor_pointer()
                            .on_click(cx.listener(|page, _, _, cx| { page.show_modes = !page.show_modes; cx.notify(); })).child("Change")))
                    .when(self.show_modes, |element| element.child(div().flex().flex_wrap().gap(px(7.0)).children([SkillMode::Off, SkillMode::Recommend, SkillMode::AutoLoad].into_iter().map(|mode| {
                        let selected = mode == mode_copy;
                        div().id(format!("company-agent-chat-mode-{}", mode.as_str())).role(gpui::Role::Button).aria_label(mode.label()).tab_index(0)
                            .px(px(8.0)).py(px(5.0)).rounded(px(5.0)).border_1().border_color(if selected { theme.solid } else { theme.border }).text_size(px(10.0)).cursor_pointer()
                            .on_click(cx.listener(move |page, _, _, cx| page.set_mode(mode, cx))).child(mode.label())
                    }))))
            )
            .when_some(self.status.clone(), |element, status| element.child(div().text_size(px(11.0)).text_color(theme.text_muted).child(status)))
            .child(div().flex().flex_col().gap(px(10.0)).children(self.turns.iter().enumerate().map(|(index, turn)| Self::turn_row(turn, index, &theme))))
            .when(self.sending, |element| element.child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Company OS is running this governed turn…")))
            .child(div().border_1().border_color(theme.border).rounded(px(8.0)).p(px(10.0)).child(self.input.clone()))
            .child(div().flex().items_center().justify_between().gap(px(12.0))
                .child(div().text_size(px(11.0)).text_color(theme.text_muted).child(if self.thread_id.is_some() { "Follow-ups continue in the same durable Company OS thread." } else { "Your first message creates the durable Company OS thread." }))
                .child(div().id("company-agent-chat-send").role(gpui::Role::Button).aria_label("Send to Company AgentChat").tab_index(if self.sending { -1 } else { 0 })
                    .px(px(14.0)).py(px(8.0)).rounded(px(7.0)).bg(theme.solid).text_color(theme.on_solid).text_size(px(12.0))
                    .when(!self.sending, |element| element.cursor_pointer().on_click(cx.listener(|page, _, _, cx| page.send(cx))))
                    .child(if self.sending { "Working…" } else { "Send" })))
            .into_any_element()
    }
}
