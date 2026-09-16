//! One persisted, reviewable design session for creating or adapting an agent.
//! All authority and durable writes remain behind the Company OS RPC service.
use crate::composer::{ComposerInput, ComposerInputEvent};
use crate::state::AppState;
use crate::theme::Theme;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, KeyDownEvent, Render, Role, SharedString,
    Subscription, Task, Window, div, prelude::*, px,
};
use zeron_rpc::{
    AgentBlueprint, AgentBuilderContext, AgentBuilderEditParams, AgentBuilderTurnParams,
    ApplyAgentBuilderParams, PreviewAgentBuilderParams, ReadAgentBuilderParams, methods,
};

mod review;
mod view;

#[derive(Clone)]
pub(super) enum AgentBuilderEvent {
    Applied(String),
    Connectors,
    Close,
}
#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Load,
    Recover,
    Save,
    Chat,
    Preview,
    Apply,
}

pub(super) struct AgentBuilderPanel {
    state: Entity<AppState>,
    agent_id: Option<String>,
    context: Option<AgentBuilderContext>,
    request: Entity<ComposerInput>,
    name: Entity<ComposerInput>,
    title: Entity<ComposerInput>,
    instructions: Entity<ComposerInput>,
    outcomes: Entity<ComposerInput>,
    boundaries: Entity<ComposerInput>,
    budget: Entity<ComposerInput>,
    accounts: Entity<ComposerInput>,
    sample: Entity<ComposerInput>,
    search: Entity<ComposerInput>,
    activate: bool,
    busy: Option<Operation>,
    pending_send: bool,
    dirty: bool,
    edit_generation: u64,
    fingerprint: serde_json::Value,
    preview_current: bool,
    expanded_skill: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    task: Option<Task<()>>,
    debounce: Option<Task<()>>,
    _events: Vec<Subscription>,
}
impl EventEmitter<AgentBuilderEvent> for AgentBuilderPanel {}

impl AgentBuilderPanel {
    pub(super) fn new(
        state: Entity<AppState>,
        agent_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = cx.new(|cx| ComposerInput::new("Describe the work you want help with…", cx));
        let name = cx.new(|cx| ComposerInput::new("Agent name", cx));
        let title = cx.new(|cx| ComposerInput::new("Job title", cx));
        let instructions = cx.new(|cx| ComposerInput::new("Responsibilities and instructions", cx));
        let outcomes = cx.new(|cx| ComposerInput::new("One expected result per line", cx));
        let boundaries =
            cx.new(|cx| ComposerInput::new("When to ask you; one boundary per line", cx));
        let budget = cx.new(|cx| ComposerInput::new("Optional monthly USD budget", cx));
        let accounts =
            cx.new(|cx| ComposerInput::new("One service per line: service — reason", cx));
        let sample =
            cx.new(|cx| ComposerInput::new("An example request this agent might receive", cx));
        let search = cx.new(|cx| ComposerInput::new("Search skills by name or purpose", cx));
        let mut events: Vec<_> = [
            &request,
            &name,
            &title,
            &instructions,
            &outcomes,
            &boundaries,
            &budget,
            &accounts,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe(input, |panel: &mut Self, _, event, cx| {
                if matches!(event, ComposerInputEvent::Edited) {
                    panel.edited(cx);
                }
            })
        })
        .collect();
        events.push(cx.subscribe(&request, |panel: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                panel.send(cx);
            }
        }));
        events.push(cx.subscribe(&sample, |panel: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                // Programmatic restoration is not a new sample.
                if panel
                    .context
                    .as_ref()
                    .and_then(|v| v.session.example.as_ref())
                    .is_none_or(|e| e.sample != panel.sample.read(cx).text())
                {
                    panel.preview_current = false;
                }
                panel.edited(cx);
                cx.notify();
            }
        }));
        events.push(cx.subscribe(&search, |_: &mut Self, _, _, cx| cx.notify()));
        let mut panel = Self {
            state,
            agent_id,
            context: None,
            request,
            name,
            title,
            instructions,
            outcomes,
            boundaries,
            budget,
            accounts,
            sample,
            search,
            activate: false,
            busy: None,
            pending_send: false,
            dirty: false,
            edit_generation: 0,
            fingerprint: serde_json::Value::Null,
            preview_current: false,
            expanded_skill: None,
            error: None,
            notice: None,
            task: None,
            debounce: None,
            _events: events,
        };
        panel.load(false, cx);
        panel
    }

    fn draft(&self, cx: &Context<Self>) -> Result<Option<AgentBlueprint>, String> {
        let Some(mut draft) = self.context.as_ref().and_then(|c| c.session.draft.clone()) else {
            return Ok(None);
        };
        if self.agent_id.is_none() {
            draft.name = self.name.read(cx).text().trim().into();
        }
        draft.title = self.title.read(cx).text().trim().into();
        draft.instructions = self.instructions.read(cx).text().trim_end().into();
        draft.outcomes = lines(self.outcomes.read(cx).text());
        draft.boundaries = lines(self.boundaries.read(cx).text());
        draft.budget_monthly_cents = super::parse_budget_dollars(self.budget.read(cx).text())?;
        draft.account_needs = lines(self.accounts.read(cx).text())
            .into_iter()
            .map(|line| {
                let (service, reason) = line
                    .split_once('—')
                    .unwrap_or((&line, "Requested account access"));
                zeron_rpc::BuilderAccountNeed {
                    service: service.trim().into(),
                    reason: reason.trim().into(),
                }
            })
            .collect();
        Ok(Some(draft))
    }

    fn edit(&self, cx: &Context<Self>) -> Result<AgentBuilderEditParams, String> {
        let session = &self
            .context
            .as_ref()
            .ok_or("The design session is still loading.")?
            .session;
        Ok(AgentBuilderEditParams {
            agent_id: self.agent_id.clone(),
            session_id: session.session_id.clone(),
            revision: session.revision,
            draft: self.draft(cx)?,
            unsent: self.request.read(cx).text().into(),
        })
    }

    fn current_fingerprint(&self, cx: &Context<Self>) -> serde_json::Value {
        serde_json::json!({"sample": self.sample.read(cx).text(), "request": self.request.read(cx).text(), "name": self.name.read(cx).text(), "title": self.title.read(cx).text(), "instructions": self.instructions.read(cx).text(), "outcomes": self.outcomes.read(cx).text(), "boundaries": self.boundaries.read(cx).text(), "budget": self.budget.read(cx).text(), "accounts": self.accounts.read(cx).text(), "skills": self.context.as_ref().and_then(|c| c.session.draft.as_ref()).map(|d| (&d.skill_refs, &d.new_skills))})
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        if self.context.is_none() {
            return;
        }
        let fingerprint = self.current_fingerprint(cx);
        if fingerprint == self.fingerprint {
            return;
        }
        self.fingerprint = fingerprint;
        self.edit_generation = self.edit_generation.wrapping_add(1);
        self.dirty = true;
        self.preview_current = false;
        self.notice = None;
        self.schedule_save(cx);
        cx.notify();
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(700))
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.busy.is_none() && panel.dirty {
                    panel.save(cx);
                }
            });
        }));
    }

    fn load(&mut self, fresh: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if fresh {
            self.activate = false;
        }
        let params = ReadAgentBuilderParams {
            agent_id: self.agent_id.clone(),
            start_fresh: fresh,
        };
        self.call(
            Operation::Load,
            methods::READ_COMPANY_AGENT_BUILDER,
            serde_json::to_value(params).unwrap(),
            cx,
        );
    }
    fn recover(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let params = ReadAgentBuilderParams {
            agent_id: self.agent_id.clone(),
            start_fresh: false,
        };
        self.call(
            Operation::Recover,
            methods::READ_COMPANY_AGENT_BUILDER,
            serde_json::to_value(params).unwrap(),
            cx,
        );
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        match self.edit(cx) {
            Ok(edit) => self.call(
                Operation::Save,
                methods::SAVE_COMPANY_AGENT_BUILDER_DRAFT,
                serde_json::to_value(edit).unwrap(),
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
    fn send(&mut self, cx: &mut Context<Self>) {
        if self.busy == Some(Operation::Save) {
            self.pending_send = true;
            cx.notify();
            return;
        }
        if self.busy.is_some() {
            return;
        }
        let message = self.request.read(cx).text().trim().to_owned();
        if message.is_empty() {
            return;
        }
        match self.edit(cx) {
            Ok(edit) => {
                self.preview_current = false;
                self.call(
                    Operation::Chat,
                    methods::CHAT_COMPANY_AGENT_BUILDER,
                    serde_json::to_value(AgentBuilderTurnParams { edit, message }).unwrap(),
                    cx,
                );
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
    fn preview(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let sample = self.sample.read(cx).text().trim().to_owned();
        if sample.is_empty() {
            self.error = Some("Add an example request first.".into());
            cx.notify();
            return;
        }
        match self.edit(cx) {
            Ok(edit) => self.call(
                Operation::Preview,
                methods::PREVIEW_COMPANY_AGENT_BUILDER,
                serde_json::to_value(PreviewAgentBuilderParams { edit, sample }).unwrap(),
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }
    fn can_apply(&self) -> bool {
        self.busy.is_none()
            && self.preview_current
            && self.context.as_ref().is_some_and(|c| {
                c.session.draft.is_some()
                    && c.session.questions.is_empty()
                    && c.session.applied_agent_id.is_none()
            })
    }
    fn apply(&mut self, cx: &mut Context<Self>) {
        if !self.can_apply() {
            return;
        }
        match self.edit(cx) {
            Ok(edit) => self.call(
                Operation::Apply,
                methods::APPLY_COMPANY_AGENT_BUILDER,
                serde_json::to_value(ApplyAgentBuilderParams {
                    edit,
                    activate: self.activate,
                })
                .unwrap(),
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn call(
        &mut self,
        operation: Operation,
        method: &'static str,
        params: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Reconnect to Company OS to save or continue this design.".into());
            cx.notify();
            return;
        };
        self.busy = Some(operation);
        self.error = None;
        let generation = self.edit_generation;
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(method, params).await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = None;
                let changed = panel.edit_generation != generation || operation == Operation::Recover;
                match result {
                    Ok(value) => match serde_json::from_value::<AgentBuilderContext>(value) {
                        Ok(mut context) if context.session.schema == "company.agent_builder_draft.v1"
                            && context.session.agent_id == panel.agent_id
                            && panel.context.as_ref().is_none_or(|old| old.company_id == context.company_id
                                && (matches!(operation, Operation::Load | Operation::Recover)
                                    || (old.session.session_id == context.session.session_id
                                        && context.session.revision >= old.session.revision))) => {
                            if changed {
                                // Keep edits typed during a request; accept only the new server revision.
                                context.session.draft = panel.draft(cx).unwrap_or_else(|_| panel.context.as_ref().and_then(|c| c.session.draft.clone()));
                                context.session.unsent = panel.request.read(cx).text().into();
                                context.session.example = None;
                                panel.preview_current = false;
                                panel.notice = Some(if operation == Operation::Recover { "Saved session reloaded. Your local edits are preserved; review them before saving." } else { "Your newer edits are preserved. Review them and preview again." }.into());
                            } else {
                                panel.restore(&context, operation, cx);
                                panel.dirty = false;
                                panel.preview_current = context.session.example.as_ref().is_some_and(|e| e.sample == panel.sample.read(cx).text());
                                panel.notice = context.session.notice.clone();
                            }
                            if let Some(id) = &context.session.applied_agent_id {
                                if panel.context.as_ref().and_then(|c| c.session.applied_agent_id.as_ref()) != Some(id) {
                                    cx.emit(AgentBuilderEvent::Applied(id.clone()));
                                }
                                panel.notice = Some(context.session.notice.clone().unwrap_or_else(|| "Your reviewed agent design was applied. Return to All agents to manage it.".into()));
                            }
                            panel.context = Some(context);
                            panel.fingerprint = panel.current_fingerprint(cx);
                            if changed && operation != Operation::Recover && panel.context.as_ref().is_none_or(|c| c.session.applied_agent_id.is_none()) { panel.schedule_save(cx); }
                        }
                        _ => panel.error = Some("The design response did not match this session. Your edits are still here.".into()),
                    },
                    Err(error) => panel.error = Some(safe_error(&error)),
                }
                if panel.pending_send {
                    panel.pending_send = false;
                    if panel.error.is_none() { panel.send(cx); }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn restore(
        &mut self,
        context: &AgentBuilderContext,
        operation: Operation,
        cx: &mut Context<Self>,
    ) {
        self.request
            .update(cx, |i, cx| i.set_text(context.session.unsent.clone(), cx));
        if let Some(draft) = &context.session.draft {
            for (input, value) in [
                (&self.name, draft.name.clone()),
                (&self.title, draft.title.clone()),
                (&self.instructions, draft.instructions.clone()),
                (&self.outcomes, draft.outcomes.join("\n")),
                (&self.boundaries, draft.boundaries.join("\n")),
                (
                    &self.budget,
                    draft
                        .budget_monthly_cents
                        .map(super::format_budget_dollars)
                        .unwrap_or_default(),
                ),
                (
                    &self.accounts,
                    draft
                        .account_needs
                        .iter()
                        .map(|a| format!("{} — {}", a.service, a.reason))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ] {
                input.update(cx, |i, cx| i.set_text(value, cx));
            }
        }
        if matches!(operation, Operation::Load | Operation::Preview) {
            if let Some(example) = &context.session.example {
                self.sample
                    .update(cx, |i, cx| i.set_text(example.sample.clone(), cx));
            }
        }
    }

    fn toggle_skill(&mut self, slug: String, cx: &mut Context<Self>) {
        if self.context.as_ref().is_some_and(|c| {
            c.skills
                .iter()
                .any(|s| s.slug == slug && s.readiness == "disabled")
                && c.session
                    .draft
                    .as_ref()
                    .is_some_and(|d| !d.skill_refs.contains(&slug))
        }) {
            self.error = Some("This skill is disabled. Choose an available skill or review it in the skill library.".into());
            cx.notify();
            return;
        }
        if let Some(draft) = self.context.as_mut().and_then(|c| c.session.draft.as_mut()) {
            if draft.skill_refs.contains(&slug) {
                draft.skill_refs.retain(|s| s != &slug);
            } else {
                draft.skill_refs.push(slug.clone());
            }
            self.expanded_skill = Some(slug);
            self.edited(cx);
        }
    }
    fn remove_generated(&mut self, slug: String, cx: &mut Context<Self>) {
        if let Some(draft) = self.context.as_mut().and_then(|c| c.session.draft.as_mut()) {
            draft.new_skills.retain(|s| s.slug != slug);
            self.edited(cx);
        }
    }
}
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .collect()
}
fn safe_error(error: &zeron_rpc::RpcError) -> String {
    match error {
        zeron_rpc::RpcError::Failed(message) if message.starts_with("Agent builder:") => message.clone(),
        zeron_rpc::RpcError::UnknownMethod(_) => "Update the Company OS runtime to continue with the agent builder. Your edits are preserved.".into(),
        _ => "Could not complete this step. Your edits are preserved; check your connection and try again.".into(),
    }
}
