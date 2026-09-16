//! Conversational instruction drafts. Generation has no tools; only the explicit
//! Apply action crosses the existing governed agent PATCH seam.
use crate::composer::{ComposerInput, ComposerInputEvent};
use crate::state::AppState;
use crate::theme::Theme;
use company_os_viewport::{CompanyAgentProjection, CompanyAgentsProjection};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, KeyDownEvent, Render, Role,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use zeron_rpc::{
    AgentAdaptMessage, AgentConfigurationDraft, CompanyAgentChangeProposal,
    ProposeCompanyAgentChangeParams, methods,
};

mod view;

#[derive(Clone)]
pub(super) enum AgentAdaptEvent {
    Updated(CompanyAgentProjection),
}

pub(super) struct AgentAdaptPanel {
    state: Entity<AppState>,
    base: CompanyAgentProjection,
    request: Entity<ComposerInput>,
    title: Entity<ComposerInput>,
    briefing: Entity<ComposerInput>,
    messages: Vec<AgentAdaptMessage>,
    proposal: Option<AgentConfigurationDraft>,
    proposal_current: bool,
    generating: bool,
    saving: bool,
    error: Option<String>,
    notice: Option<String>,
    task: Option<Task<()>>,
    _events: Vec<Subscription>,
}
impl EventEmitter<AgentAdaptEvent> for AgentAdaptPanel {}

impl AgentAdaptPanel {
    pub(super) fn new(
        state: Entity<AppState>,
        base: CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = cx
            .new(|cx| ComposerInput::new("What would you like this agent to do differently?", cx));
        let title = cx.new(|cx| ComposerInput::new("Proposed job title", cx));
        let briefing = cx.new(|cx| ComposerInput::new("Proposed instructions", cx));
        let mut events: Vec<Subscription> = [&title, &briefing]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event, cx| {
                    if matches!(event, ComposerInputEvent::Edited) {
                        cx.notify();
                    }
                })
            })
            .collect();
        events.push(cx.subscribe(&request, |panel, _, event, cx| match event {
            ComposerInputEvent::Submitted => panel.send(cx),
            ComposerInputEvent::Edited | ComposerInputEvent::ViewportChanged => cx.notify(),
            ComposerInputEvent::Escape => {}
            _ => {}
        }));
        Self {
            state,
            base,
            request,
            title,
            briefing,
            messages: vec![],
            proposal: None,
            proposal_current: false,
            generating: false,
            saving: false,
            error: None,
            notice: None,
            task: None,
            _events: events,
        }
    }

    fn edited_draft(&self, cx: &Context<Self>) -> Option<AgentConfigurationDraft> {
        self.proposal.as_ref().map(|_| AgentConfigurationDraft {
            title: self.title.read(cx).text().trim().to_owned(),
            briefing: self.briefing.read(cx).text().trim_end().to_owned(),
        })
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if self.generating || self.saving {
            return;
        }
        let request = self.request.read(cx).text().trim().to_owned();
        if request.is_empty() {
            return;
        }
        if request.chars().count() > 4000 {
            self.error = Some("Keep each message under 4,000 characters.".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Reconnect to Company OS, then try again.".into());
            cx.notify();
            return;
        };
        let params = ProposeCompanyAgentChangeParams {
            agent_id: self.base.agent_id.clone(),
            request: request.clone(),
            history: self
                .messages
                .iter()
                .rev()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect(),
            base_title: self.base.title.clone(),
            base_briefing: self.base.briefing.clone(),
            draft: self.edited_draft(cx),
        };
        self.generating = true;
        self.error = None;
        self.notice = None;
        // A new request invalidates Apply until a fresh proposal has arrived.
        self.proposal_current = false;
        self.messages.push(AgentAdaptMessage {
            role: "user".into(),
            content: request,
        });
        if self.messages.len() > 20 {
            self.messages.drain(..self.messages.len() - 20);
        }
        self.request.update(cx, |input, cx| input.set_text("", cx));
        self.task =
            Some(cx.spawn(async move |this, cx| {
                let result = engine
                    .client()
                    .call(
                        methods::PROPOSE_COMPANY_AGENT_CHANGE,
                        serde_json::to_value(params).expect("serializable adaptation request"),
                    )
                    .await;
                let _ =
                    this.update(cx, |panel, cx| {
                        panel.generating = false;
                        match result {
                            Ok(value) => {
                                match serde_json::from_value::<CompanyAgentChangeProposal>(value) {
                                Ok(proposal)
                                    if proposal.agent_id == panel.base.agent_id
                                        && proposal.company_id == panel.base.company_id =>
                                {
                                    panel.messages.push(AgentAdaptMessage {
                                        role: "assistant".into(),
                                        content: proposal.reply,
                                    });
                                    if let Some(draft) = &proposal.draft {
                                        panel.title.update(cx, |input, cx| {
                                            input.set_text(draft.title.clone(), cx)
                                        });
                                        panel.briefing.update(cx, |input, cx| {
                                            input.set_text(draft.briefing.clone(), cx)
                                        });
                                    }
                                    panel.proposal_current = proposal.draft.is_some();
                            if proposal.draft.is_some() { panel.proposal = proposal.draft; }
                                }
                                _ => panel.error = Some(
                                    "The proposal did not match this agent. Nothing was changed."
                                        .into(),
                                ),
                            }
                            }
                            Err(error) => panel.error = Some(proposal_error(&error)),
                        }
                        cx.notify();
                    });
            }));
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.generating || self.saving || !self.proposal_current {
            return;
        }
        let Some(draft) = self.edited_draft(cx) else {
            return;
        };
        if draft.title.is_empty()
            || draft.title.chars().count() > 160
            || draft.briefing.trim().is_empty()
            || draft.briefing.chars().count() > 8000
        {
            self.error = Some(
                "Use a job title of 1–160 characters and instructions of 1–8,000 characters."
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Reconnect to Company OS, then try again.".into());
            cx.notify();
            return;
        };
        let base = self.base.clone();
        self.saving = true;
        self.error = None;
        self.notice = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = async {
                let roster = engine.client().call(methods::READ_COMPANY_AGENTS, serde_json::json!({})).await.map_err(|_| "Could not refresh the agent. Nothing was saved.")?;
                let roster: CompanyAgentsProjection = serde_json::from_value(roster).map_err(|_| "Could not verify the agent. Nothing was saved.")?;
                let current = roster.agents.iter().find(|agent| agent.agent_id == base.agent_id && agent.company_id == base.company_id)
                    .filter(|_| roster.company_id == base.company_id).ok_or("This agent is no longer available in this company.")?;
                let patch = reviewed_instruction_patch(&base, current, &draft)?;
                let value = engine.client().call(methods::PATCH_COMPANY_AGENT, patch).await
                    .map_err(|_| "The save could not be confirmed. Refresh the profile before trying again.")?;
                let updated: CompanyAgentProjection = serde_json::from_value(value).map_err(|_| "The save response could not be verified. Refresh the profile before trying again.")?;
                if updated.agent_id != base.agent_id || updated.company_id != base.company_id || updated.title.as_deref() != Some(draft.title.as_str()) || updated.briefing.as_deref() != Some(draft.briefing.as_str()) {
                    return Err("The returned settings did not match the reviewed change. Refresh the profile before trying again.");
                }
                Ok(updated)
            }.await;
            let _ = this.update(cx, |panel, cx| {
                panel.saving = false;
                match result {
                    Ok(updated) => {
                        panel.base = updated.clone(); panel.proposal = None;
                        panel.proposal_current = false;
                        panel.notice = Some("Instructions saved. Skills, account access, budget and status were unchanged.".into());
                        cx.emit(AgentAdaptEvent::Updated(updated));
                    }
                    Err(error) => panel.error = Some(error.into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        if self.generating || self.saving {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let id = self.base.agent_id.clone();
        let company_id = self.base.company_id.clone();
        self.generating = true;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::READ_COMPANY_AGENTS, serde_json::json!({}))
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.generating = false;
                let current = result
                    .ok()
                    .and_then(|value| serde_json::from_value::<CompanyAgentsProjection>(value).ok())
                    .filter(|roster| roster.company_id == company_id)
                    .and_then(|roster| {
                        roster
                            .agents
                            .into_iter()
                            .find(|agent| agent.agent_id == id && agent.company_id == company_id)
                    });
                if let Some(current) = current {
                    panel.base = current;
                    panel.messages.clear();
                    panel.proposal = None;
                    panel.proposal_current = false;
                    panel.error = None;
                    panel.request.update(cx, |input, cx| input.set_text("", cx));
                    panel.notice =
                        Some("New chat started from the agent's current instructions.".into());
                } else {
                    panel.error =
                        Some("Could not reload the agent. Your draft is still here.".into());
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn control(
        &self,
        id: &'static str,
        label: &'static str,
        action: fn(&mut Self, &mut Context<Self>),
        primary: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .tab_index(0)
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(7.0))
            .bg(if primary {
                theme.solid
            } else {
                theme.element_hover
            })
            .text_color(if primary { theme.on_solid } else { theme.text })
            .text_size(px(13.0))
            .cursor_pointer()
            .focus_visible(|s| s.border_1().border_color(theme.text_muted))
            .on_click(cx.listener(move |panel, _, _, cx| action(panel, cx)))
            .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    action(panel, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }
}

/// The Apply boundary accepts only the exact reviewed agent's instruction fields.
fn reviewed_instruction_patch(
    base: &CompanyAgentProjection,
    current: &CompanyAgentProjection,
    draft: &AgentConfigurationDraft,
) -> Result<serde_json::Value, &'static str> {
    if current.agent_id != base.agent_id || current.company_id != base.company_id {
        return Err("The current record does not belong to this agent.");
    }
    if current.title != base.title || current.briefing != base.briefing {
        return Err(
            "This agent's instructions changed elsewhere. Keep your draft, then start a new chat from its current profile.",
        );
    }
    if draft.title.trim().is_empty()
        || draft.title.chars().count() > 160
        || draft.briefing.trim().is_empty()
        || draft.briefing.chars().count() > 8000
    {
        return Err("The proposed title or instructions exceed the editor limits.");
    }
    Ok(
        serde_json::json!({"agentId": base.agent_id, "title": draft.title, "briefing": draft.briefing}),
    )
}

fn proposal_error(error: &zeron_rpc::RpcError) -> String {
    match error {
        zeron_rpc::RpcError::UnknownMethod(_) => "Update the desktop runtime to use adaptation chat. Nothing was changed.".into(),
        // Engine errors use a fixed allowlisted vocabulary; never echo arbitrary transport text.
        zeron_rpc::RpcError::Failed(message) if message.starts_with("Agent adaptation:") => message.clone(),
        _ => "Could not prepare a proposal. Check the company model and connection, then try again. Nothing was changed.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn agent() -> CompanyAgentProjection {
        serde_json::from_value(serde_json::json!({
            "agentId":"00000000-0000-0000-0000-000000000001", "companyId":"00000000-0000-0000-0000-000000000002",
            "name":"assistant", "role":"worker", "status":"active", "title":"Assistant", "briefing":"Prepare drafts.", "skillRefs":["summarize"]
        })).unwrap()
    }
    fn draft() -> AgentConfigurationDraft {
        AgentConfigurationDraft {
            title: "Operations assistant".into(),
            briefing: "Prepare concise drafts.".into(),
        }
    }
    #[test]
    fn reviewed_changes_only_patch_instruction_fields() {
        let base = agent();
        let mut current = base.clone();
        current.budget_monthly_cents = Some(5000);
        current.skill_refs.push("review".into());
        assert_eq!(
            reviewed_instruction_patch(&base, &current, &draft()).unwrap(),
            serde_json::json!({"agentId":base.agent_id,"title":"Operations assistant","briefing":"Prepare concise drafts."})
        );
    }
    #[test]
    fn reviewed_changes_refuse_a_stale_or_different_agent() {
        let base = agent();
        let mut current = base.clone();
        current.briefing = Some("Changed by another operator.".into());
        assert!(reviewed_instruction_patch(&base, &current, &draft()).is_err());
        current = base.clone();
        current.agent_id = "other".into();
        assert!(reviewed_instruction_patch(&base, &current, &draft()).is_err());
        current = base.clone();
        current.company_id = "other".into();
        assert!(reviewed_instruction_patch(&base, &current, &draft()).is_err());
    }
    #[test]
    fn reviewed_changes_cannot_blank_or_exceed_projected_instructions() {
        let base = agent();
        let mut proposed = draft();
        proposed.briefing = " ".into();
        assert!(reviewed_instruction_patch(&base, &base, &proposed).is_err());
        proposed.briefing = "x".repeat(8001);
        assert!(reviewed_instruction_patch(&base, &base, &proposed).is_err());
    }
}
