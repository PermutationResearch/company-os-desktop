//! Editable skill assignments. Skills describe methods, not external access grants.

use super::*;
use company_os_viewport::{COMPANY_AGENTS_SCHEMA, COMPANY_SKILLS_SCHEMA, CompanySkillProjection};
use gpui::{EventEmitter, FontWeight, KeyDownEvent, Role};

#[derive(Clone, Debug)]
pub(super) enum AgentCapabilitiesEvent {
    Updated(CompanyAgentProjection),
}

pub(super) struct AgentCapabilitiesPanel {
    state: Entity<AppState>,
    agent: CompanyAgentProjection,
    draft: Vec<String>,
    catalog: Option<CompanySkillsProjection>,
    editing: bool,
    loading: bool,
    saving: bool,
    error: Option<&'static str>,
    notice: Option<&'static str>,
    task: Option<Task<()>>,
    search: Entity<ComposerInput>,
    _search_event: Subscription,
}

impl EventEmitter<AgentCapabilitiesEvent> for AgentCapabilitiesPanel {}

#[derive(Clone, Copy)]
enum Action {
    Manage,
    Save,
    Discard,
    Reload,
}

impl AgentCapabilitiesPanel {
    pub(super) fn new(
        state: Entity<AppState>,
        agent: CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| ComposerInput::new("Find a registered company skill", cx));
        let search_event = cx.subscribe(&search, |_, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                cx.notify();
            }
        });
        let mut panel = Self {
            state,
            draft: agent.skill_refs.clone(),
            agent,
            catalog: None,
            editing: false,
            loading: false,
            saving: false,
            error: None,
            notice: None,
            task: None,
            search,
            _search_event: search_event,
        };
        panel.load(cx);
        panel
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.saving {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Connect to Company OS, then reload skills.");
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        self.notice = None;
        let agent_id = self.agent.agent_id.clone();
        let company_id = self.agent.company_id.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let catalog = engine
                .client()
                .call(methods::READ_COMPANY_SKILLS, serde_json::json!({}))
                .await;
            let roster = engine
                .client()
                .call(methods::READ_COMPANY_AGENTS, serde_json::json!({}))
                .await;
            let result = catalog
                .ok()
                .and_then(|value| serde_json::from_value::<CompanySkillsProjection>(value).ok())
                .zip(roster.ok().and_then(|value| {
                    serde_json::from_value::<CompanyAgentsProjection>(value).ok()
                }))
                .and_then(|(catalog, roster)| {
                    if catalog.company_id != company_id
                        || roster.company_id != company_id
                        || catalog.schema != COMPANY_SKILLS_SCHEMA
                        || roster.schema != COMPANY_AGENTS_SCHEMA
                    {
                        return None;
                    }
                    roster
                        .agents
                        .into_iter()
                        .find(|agent| agent.agent_id == agent_id && agent.company_id == company_id)
                        .map(|agent| (catalog, agent))
                });
            let _ = this.update(cx, |panel, cx| {
                panel.loading = false;
                match result {
                    Some((catalog, agent)) => {
                        panel.draft = agent.skill_refs.clone();
                        panel.agent = agent.clone();
                        panel.catalog = Some(catalog);
                        cx.emit(AgentCapabilitiesEvent::Updated(agent));
                    }
                    None => panel.error = Some("Skills could not be loaded. Reload to try again."),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle(&mut self, slug: String, cx: &mut Context<Self>) {
        if !self.editing || self.loading || self.saving {
            return;
        }
        if self
            .draft
            .iter()
            .any(|item| item.eq_ignore_ascii_case(&slug))
        {
            self.draft.retain(|item| !item.eq_ignore_ascii_case(&slug));
        } else {
            self.draft.push(slug);
        }
        self.notice = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.saving || self.draft == self.agent.skill_refs {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Connect to Company OS before saving skills.");
            cx.notify();
            return;
        };
        self.saving = true;
        self.error = None;
        self.notice = None;
        let baseline = self.agent.clone();
        let draft = self.draft.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            // Fail closed on a stale roster. This is a client-side recheck, not
            // an atomic compare-and-swap; server mutation admission is unchanged.
            let result = async {
                let value = engine.client().call(methods::READ_COMPANY_AGENTS, serde_json::json!({})).await
                    .map_err(|_| "Could not check current assignments. Your draft is still here.")?;
                let roster: CompanyAgentsProjection = serde_json::from_value(value)
                    .map_err(|_| "Could not read current assignments. Your draft is still here.")?;
                if roster.company_id != baseline.company_id || roster.schema != COMPANY_AGENTS_SCHEMA {
                    return Err("Could not verify this company's assignments. Reload before saving.");
                }
                let current = roster.agents.iter().find(|agent| agent.agent_id == baseline.agent_id && agent.company_id == baseline.company_id)
                    .ok_or("This agent is no longer available. Reload before making changes.")?;
                if current.skill_refs != baseline.skill_refs {
                    return Err("Skills changed elsewhere. Reload and discard this draft before editing again.");
                }
                let value = engine.client().call(methods::PATCH_COMPANY_AGENT_SKILLS, serde_json::json!({
                    "agentId": baseline.agent_id,
                    "skillRefs": draft,
                })).await.map_err(|_| "Save could not be confirmed. Reload before retrying.")?;
                let updated: CompanyAgentProjection = serde_json::from_value(value)
                    .map_err(|_| "Save could not be confirmed. Reload before retrying.")?;
                let expected: std::collections::BTreeSet<_> = draft.iter().map(|slug| slug.to_ascii_lowercase()).collect();
                let returned: std::collections::BTreeSet<_> = updated.skill_refs.iter().map(|slug| slug.to_ascii_lowercase()).collect();
                if updated.agent_id != baseline.agent_id || updated.company_id != baseline.company_id || returned != expected {
                    return Err("Save could not be confirmed. Reload before retrying.");
                }
                Ok(updated)
            }.await;
            let _ = this.update(cx, |panel, cx| {
                panel.saving = false;
                match result {
                    Ok(agent) => {
                        panel.draft = agent.skill_refs.clone();
                        panel.agent = agent.clone();
                        panel.editing = false;
                        panel.notice = Some("Skills saved.");
                        cx.emit(AgentCapabilitiesEvent::Updated(agent));
                    }
                    Err(message) => panel.error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.loading || self.saving {
            return;
        }
        match action {
            Action::Manage => {
                self.editing = true;
                self.notice = None;
            }
            Action::Discard => {
                self.draft = self.agent.skill_refs.clone();
                self.editing = false;
                self.error = None;
            }
            Action::Save => self.save(cx),
            Action::Reload => self.load(cx),
        }
        cx.notify();
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        action: Action,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let enabled = !self.loading
            && !self.saving
            && (!matches!(action, Action::Save) || self.draft != self.agent.skill_refs);
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .tab_index(if enabled { 0 } else { -1 })
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .text_size(px(12.0))
            .text_color(if enabled {
                theme.text
            } else {
                theme.text_faint
            })
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
            })
            .focus_visible(|style| style.bg(theme.element_active))
            .on_click(cx.listener(move |panel, _, _, cx| {
                if enabled {
                    panel.act(action, cx);
                }
            }))
            .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                if enabled && matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    panel.act(action, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }

    fn skill_row(
        &self,
        slug: &str,
        skill: Option<&CompanySkillProjection>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let selected = self
            .draft
            .iter()
            .any(|item| item.eq_ignore_ascii_case(slug));
        let name = skill
            .map(|skill| skill.name.clone())
            .unwrap_or_else(|| slug.to_owned());
        let description = skill
            .map(|skill| skill.description.clone())
            .unwrap_or_else(|| {
                "Assigned reference • unavailable in the current catalog".to_owned()
            });
        let click_slug = slug.to_owned();
        let key_slug = click_slug.clone();
        div()
            .id(SharedString::from(format!("agent-capability-{slug}")))
            .flex()
            .items_start()
            .gap(px(12.0))
            .py(px(10.0))
            .px(px(8.0))
            .border_b_1()
            .border_color(theme.border)
            .when(self.editing, |el| {
                el.role(Role::Button)
                    .aria_label(SharedString::from(format!(
                        "{} {name}",
                        if selected { "Remove" } else { "Add" }
                    )))
                    .tab_index(if self.loading || self.saving { -1 } else { 0 })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .on_click(
                        cx.listener(move |panel, _, _, cx| panel.toggle(click_slug.clone(), cx)),
                    )
                    .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            panel.toggle(key_slug.clone(), cx);
                        }
                    }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(theme.text)
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(description)),
                    ),
            )
            .when(self.editing, |el| {
                el.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(if selected { "✓ Selected" } else { "+ Add" }),
                )
            })
            .into_any_element()
    }
}

impl Render for AgentCapabilitiesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let mut rows = Vec::new();
        let query = self.search.read(cx).text().trim().to_lowercase();
        let matches_query = |slug: &str, skill: Option<&CompanySkillProjection>| {
            !self.editing
                || query.is_empty()
                || slug.to_lowercase().contains(&query)
                || skill.is_some_and(|skill| {
                    skill.name.to_lowercase().contains(&query)
                        || skill.description.to_lowercase().contains(&query)
                })
        };
        // Preserve unresolved assignments visibly: hiding them would make save
        // appear to remove capabilities the operator never had a chance to see.
        for slug in &self.draft {
            let skill = self.catalog.as_ref().and_then(|catalog| {
                catalog
                    .skills
                    .iter()
                    .find(|skill| skill.slug.eq_ignore_ascii_case(slug))
            });
            if matches_query(slug, skill) {
                rows.push(self.skill_row(slug, skill, cx));
            }
        }
        if self.editing {
            // Removed unresolved references remain available to reselect.
            for slug in &self.agent.skill_refs {
                if !self
                    .draft
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(slug))
                    && !self.catalog.as_ref().is_some_and(|catalog| {
                        catalog
                            .skills
                            .iter()
                            .any(|skill| skill.slug.eq_ignore_ascii_case(slug))
                    })
                {
                    if matches_query(slug, None) {
                        rows.push(self.skill_row(slug, None, cx));
                    }
                }
            }
            if let Some(catalog) = &self.catalog {
                for skill in &catalog.skills {
                    if !self
                        .draft
                        .iter()
                        .any(|slug| slug.eq_ignore_ascii_case(&skill.slug))
                    {
                        if matches_query(&skill.slug, Some(skill)) {
                            rows.push(self.skill_row(&skill.slug, Some(skill), cx));
                        }
                    }
                }
            }
        }
        let empty = rows.is_empty();
        div().id("agent-capabilities").w_full().flex().flex_col().gap(px(10.0)).pt(px(20.0)).border_t_1().border_color(theme.border)
            .child(div().flex().items_center().justify_between().gap(px(10.0))
                .child(div().text_size(px(15.0)).font_weight(FontWeight::MEDIUM).child("Company-registered skills"))
                .when(!self.editing, |el| el.child(self.button("agent-skills-manage", "Manage company skills", Action::Manage, cx))))
            .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted).child("Methods this agent can use for its work. Skills do not connect accounts or grant access."))
            .when(self.editing, |el| el.child(div().w_full().px(px(12.0)).py(px(10.0)).rounded(px(6.0))
                .border_1().border_color(theme.border).bg(theme.input_bg).child(self.search.clone())))
            .when(self.loading, |el| el.child(div().text_size(px(12.0)).child("Loading skills…")))
            .when(empty && !self.loading, |el| el.child(div().text_size(px(13.0)).text_color(theme.text_muted).child(if self.editing && !query.is_empty() { "No matching skills. Try a different search." } else { "No company skills selected. Manage company skills here, or browse the full library below." })))
            .child(div().id("agent-skills-list").max_h(px(320.0)).overflow_y_scroll().children(rows))
            .when_some(self.error, |el, error| el.child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.danger).child(error))
                .child(self.button("agent-skills-reload", "Reload skills (discards draft)", Action::Reload, cx)))
            .when_some(self.notice, |el, notice| el.child(div().text_size(px(12.0)).text_color(theme.success).child(notice)))
            .when(self.editing, |el| el.child(div().flex().items_center().gap(px(8.0))
                .child(self.button("agent-skills-save", if self.saving { "Saving…" } else { "Save skills" }, Action::Save, cx))
                .child(self.button("agent-skills-discard", "Cancel", Action::Discard, cx))
                .when(self.draft != self.agent.skill_refs, |el| el.child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Unsaved changes")))))
    }
}
