//! The complete blueprint, source material, and simulated example are reviewable.
use super::*;
use gpui::FontWeight;

impl AgentBuilderPanel {
    fn field(
        &self,
        label: &'static str,
        input: Entity<ComposerInput>,
        height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_muted)
                    .child(label),
            )
            .child(super::super::AgentsPage::input_well(
                &theme, height, input, cx,
            ))
            .into_any_element()
    }
    pub(super) fn review(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let context = self.context.as_ref().expect("review has context");
        let draft = context.session.draft.as_ref().expect("review has draft");
        let example = context.session.example.clone();
        let applied = context.session.applied_agent_id.is_some();
        div().flex().flex_col().gap(px(18.0)).pt(px(24.0)).border_t_1().border_color(theme.border)
            .child(div().text_size(px(20.0)).font_weight(FontWeight::MEDIUM).child("Your agent’s blueprint"))
            .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("Adjust the design below. Changes invalidate the example so you can review the latest design."))
            .child(div().flex().flex_wrap().gap(px(16.0))
                .child(div().flex_1().min_w(px(220.0))
                    .when(self.agent_id.is_none(), |e| e.child(self.field("Name", self.name.clone(), 40.0, cx)))
                    .when(self.agent_id.is_some(), |e| e.child(div().flex().flex_col().gap(px(7.0))
                        .child(div().text_size(px(12.0)).font_weight(FontWeight::MEDIUM).text_color(theme.text_muted).child("Agent name"))
                        .child(div().py(px(10.0)).text_size(px(14.0)).child(draft.name.clone()))
                        .child(div().text_size(px(11.0)).text_color(theme.text_muted).child("Existing agent names stay fixed.")))))
                .child(div().flex_1().min_w(px(220.0)).child(self.field("Job title", self.title.clone(), 40.0, cx))))
            .child(self.field("Responsibilities and instructions", self.instructions.clone(), 170.0, cx))
            .child(div().flex().flex_wrap().gap(px(16.0))
                .child(div().flex_1().min_w(px(220.0)).child(self.field("Expected results — one per line", self.outcomes.clone(), 100.0, cx)))
                .child(div().flex_1().min_w(px(220.0)).child(self.field("Boundaries and when to ask you — one per line", self.boundaries.clone(), 100.0, cx))))
            .child(self.field("Monthly budget in USD (optional)", self.budget.clone(), 40.0, cx))
            .child(self.field("Accounts needed — service and reason, one per line", self.accounts.clone(), 85.0, cx))
            .child(div().flex().flex_wrap().gap(px(8.0)).children(context.connections.iter().map(|connection| {
                div().px(px(8.0)).py(px(5.0)).rounded(px(5.0)).bg(theme.element_hover).text_size(px(12.0))
                    .child(format!("{} · {}", connection.label, if connection.connected { "Connected" } else { "Not connected" }))
            })))
            .child(div().flex().flex_col().gap(px(8.0))
                .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted).child("Account needs describe the job; they do not grant access. Connect accounts separately. Company permissions and approval rules still apply."))
                .child(self.control("agent-builder-connectors", "Manage connected accounts", true, |_, cx| cx.emit(AgentBuilderEvent::Connectors), cx)))
            .child(self.skills(cx))
            .when(!draft.new_skills.is_empty(), |e| e.child(self.generated_skills(cx)))
            .child(div().pt(px(18.0)).border_t_1().border_color(theme.border).flex().flex_col().gap(px(12.0))
                .child(div().text_size(px(17.0)).font_weight(FontWeight::MEDIUM).child("Try an example"))
                .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted).child("This is a simulated response using the proposed instructions. It does not run tools, access accounts, or prove the workflow works."))
                .child(self.field("Example request", self.sample.clone(), 95.0, cx))
                .child(self.control("agent-builder-preview", "Generate simulated example", self.busy.is_none() && !applied, Self::preview, cx))
                .when_some(example, |e, example| e.child(div().p(px(16.0)).rounded(px(8.0)).bg(theme.element_hover).flex().flex_col().gap(px(10.0))
                    .child(div().text_size(px(12.0)).font_weight(FontWeight::MEDIUM).child(if self.preview_current { "Simulated output · current blueprint" } else { "Previous simulated output · preview again after changes" }))
                    .child(div().id("agent-builder-example-output").max_h(px(350.0)).overflow_y_scroll().text_size(px(14.0)).line_height(px(22.0)).child(example.output)))))
            .child(div().pt(px(18.0)).border_t_1().border_color(theme.border).flex().flex_col().gap(px(12.0))
                .child(div().id("agent-builder-activate").role(Role::Button).aria_label("Activate after applying").tab_index(0).cursor_pointer().text_size(px(13.0)).py(px(8.0))
                    .focus_visible(|s| s.bg(theme.element_hover))
                    .on_click(cx.listener(|p, _, _, cx| { if p.busy.is_none() { p.activate = !p.activate; cx.notify(); } }))
                    .on_key_down(cx.listener(|p, e: &KeyDownEvent, _, cx| { if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") && p.busy.is_none() { cx.stop_propagation(); p.activate = !p.activate; cx.notify(); } }))
                    .child(if self.activate { "☑ Activate after applying" } else { "☐ Activate after applying (otherwise paused)" }))
                .child(div().text_size(px(12.0)).text_color(theme.text_muted).child(if applied { "Design applied. Start a fresh design to make further changes." } else if !context.session.questions.is_empty() { "Answer the questions above before applying." } else if !self.preview_current { "Generate and review a current example before applying." } else { "Review the blueprint and skill contents above before applying." }))
                .child(self.control("agent-builder-apply", if self.agent_id.is_some() { "Apply reviewed agent design" } else { "Create reviewed agent" }, self.can_apply(), Self::apply, cx)))
            .into_any_element()
    }

    fn skills(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let context = self.context.as_ref().unwrap();
        let selected = &context.session.draft.as_ref().unwrap().skill_refs;
        let query = self.search.read(cx).text().trim().to_lowercase();
        let skills: Vec<_> = context
            .skills
            .iter()
            .filter(|skill| {
                query.is_empty()
                    || format!("{} {} {}", skill.name, skill.description, skill.slug)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        div().pt(px(15.0)).border_t_1().border_color(theme.border).flex().flex_col().gap(px(12.0))
            .child(div().text_size(px(17.0)).font_weight(FontWeight::MEDIUM).child(format!("Skills · {} selected", selected.len())))
            .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted).child("Company skills show their readiness. Library and locally imported skills are unvalidated templates; selecting one does not grant tool access."))
            .when_some(context.library_notice.clone(), |e, notice| e.child(div().text_size(px(12.0)).text_color(theme.text_muted).child(notice)))
            .child(super::super::AgentsPage::input_well(&theme, 40.0, self.search.clone(), cx))
            .when(skills.is_empty(), |e| e.child(div().text_size(px(13.0)).text_color(theme.text_muted).child("No skills match. Describe the missing capability in chat.")))
            .child(div().id("agent-builder-skill-list").max_h(px(340.0)).overflow_y_scroll().flex().flex_col().gap(px(8.0)).children(skills.into_iter().enumerate().map(|(index, skill)| {
                let checked = selected.contains(&skill.slug);
                let slug = skill.slug.clone(); let key_slug = slug.clone(); let expand = slug.clone(); let key_expand = slug.clone();
                let expanded = self.expanded_skill.as_deref() == Some(skill.slug.as_str());
                div().p(px(12.0)).rounded(px(7.0)).border_1().border_color(theme.border).flex().flex_col().gap(px(8.0))
                    .child(div().flex().justify_between().items_center().gap(px(10.0))
                        .child(div().id(("agent-builder-skill-toggle", index)).role(Role::Button).aria_label(SharedString::from(format!("{} {}", if checked { "Remove" } else { "Select" }, skill.name))).tab_index(0)
                            .cursor_pointer().text_size(px(13.0)).focus_visible(|s| s.bg(theme.element_hover))
                            .on_click(cx.listener(move |p, _, _, cx| p.toggle_skill(slug.clone(), cx)))
                            .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| { if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); p.toggle_skill(key_slug.clone(), cx); } }))
                            .child(format!("{} {}", if checked { "☑" } else { "☐" }, skill.name)))
                        .child(div().text_size(px(11.0)).text_color(theme.text_muted).child(format!("{} · {}", skill.source, skill.readiness))))
                    .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted).child(skill.description.clone()))
                    .when(checked, |e| e.child(div().id(("agent-builder-skill-read", index)).role(Role::Button).aria_label("Read skill instructions").tab_index(0).cursor_pointer().py(px(4.0)).text_size(px(12.0)).focus_visible(|s| s.bg(theme.element_hover))
                        .on_click(cx.listener(move |p, _, _, cx| { p.expanded_skill = if p.expanded_skill.as_deref() == Some(&expand) { None } else { Some(expand.clone()) }; cx.notify(); }))
                        .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| { if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); p.expanded_skill = Some(key_expand.clone()); cx.notify(); } }))
                        .child(if expanded { "Hide instructions ↑" } else { "Read instructions ↓" })))
                    .when(checked && expanded, |e| e.child(div().text_size(px(12.0)).line_height(px(20.0)).child(skill.body.clone().unwrap_or_else(|| {
                        if skill.readiness == "disabled" {
                            "This skill is disabled. Restore it in company skills or remove it from this blueprint."
                        } else if self.busy == Some(Operation::Save) {
                            "Loading selected skill instructions…"
                        } else {
                            "Instructions are unavailable. Restore the source in the skill library and reload the saved session, or remove this skill from the blueprint."
                        }.into()
                    }))))
            })))
            .into_any_element()
    }
    fn generated_skills(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let skills = &self
            .context
            .as_ref()
            .unwrap()
            .session
            .draft
            .as_ref()
            .unwrap()
            .new_skills;
        div().flex().flex_col().gap(px(12.0)).child(div().text_size(px(17.0)).font_weight(FontWeight::MEDIUM).child("New skill drafts"))
            .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Review the complete instructions. These are unvalidated templates; ask in chat to revise them."))
            .children(skills.iter().enumerate().map(|(index, skill)| {
                let slug = skill.slug.clone(); let key_slug = slug.clone();
                div().p(px(14.0)).border_1().border_color(theme.border).rounded(px(8.0)).flex().flex_col().gap(px(10.0))
                    .child(div().flex().justify_between().child(div().text_size(px(14.0)).font_weight(FontWeight::MEDIUM).child(skill.name.clone()))
                        .child(div().id(("agent-builder-remove-generated", index)).role(Role::Button).aria_label("Remove generated skill").tab_index(0).cursor_pointer().text_size(px(12.0)).text_color(theme.text_muted).focus_visible(|s| s.bg(theme.element_hover))
                            .on_click(cx.listener(move |p, _, _, cx| p.remove_generated(slug.clone(), cx)))
                            .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| { if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); p.remove_generated(key_slug.clone(), cx); } }))
                            .child("Remove")))
                    .child(div().text_size(px(12.0)).text_color(theme.text_muted).child(skill.description.clone()))
                    .child(div().id(("agent-builder-generated-body", index)).max_h(px(260.0)).overflow_y_scroll().text_size(px(12.0)).line_height(px(20.0)).child(skill.body.clone()))
            })).into_any_element()
    }
}
