//! Read an agent's purpose and recent work before opening its settings.

use super::*;

impl AgentsPage {
    pub(super) fn render_profile(
        &mut self,
        agent: &CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let name = gallery_display_name(&agent.name);
        let title = agent
            .title
            .clone()
            .unwrap_or_else(|| readable_label(&agent.role));
        let manager = agent.reports_to.as_deref().and_then(|id| {
            self.agents
                .as_ref()?
                .agents
                .iter()
                .find(|candidate| candidate.agent_id == id)
                .map(|manager| gallery_display_name(&manager.name))
        });
        let description = agent.briefing.as_deref().and_then(|briefing| {
            if self.profile_details_open {
                Some(briefing.to_owned())
            } else {
                briefing_one_liner(briefing)
            }
        });
        let tone = if agent.status == "active" {
            theme.success
        } else {
            theme.text_muted
        };

        div()
            .max_w(px(880.0))
            .mx_auto()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("company-agents-back")
                            .role(gpui::Role::Button)
                            .aria_label("All agents")
                            .tab_index(0)
                            .py(px(8.0))
                            .text_size(px(13.0))
                            .text_color(theme.text_muted)
                            .cursor_pointer()
                            .hover(|style| style.text_color(theme.text))
                            .focus_visible(|style| style.bg(theme.element_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx)))
                            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.close_editor(cx);
                                }
                            }))
                            .child("← All agents"),
                    )
                    .child(
                        div()
                            .id("company-agent-edit")
                            .role(gpui::Role::Button)
                            .aria_label("Edit settings")
                            .tab_index(0)
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(theme.border_strong)
                            .text_size(px(13.0))
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.element_hover))
                            .focus_visible(|style| style.bg(theme.element_active))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.profile_editing = true;
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.profile_editing = true;
                                    cx.notify();
                                }
                            }))
                            .child("Edit settings"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(20.0))
                    .child(avatar_element(&agent.name, 64.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(26.0))
                                    .line_height(px(34.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(SharedString::from(name)),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(title)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(div().size(px(5.0)).rounded_full().bg(tone))
                            .child(SharedString::from(if agent.status == "active" {
                                "Active".to_owned()
                            } else {
                                readable_label(&agent.status)
                            })),
                    ),
            )
            .when(self.adapt_panel.is_none(), |el| el.child(
                div().flex().flex_wrap().items_center().gap(px(12.0))
                    .child(
                        div().id("company-agent-adapt")
                            .role(gpui::Role::Button).aria_label("Adapt agent with chat").tab_index(0)
                            .px(px(16.0)).py(px(10.0)).rounded(px(6.0))
                            .bg(theme.text).text_color(theme.bg).text_size(px(13.0))
                            .font_weight(gpui::FontWeight::MEDIUM).cursor_pointer()
                            .hover(|style| style.bg(theme.text_muted))
                            .focus_visible(|style| style.bg(theme.text_muted))
                            .on_click(cx.listener(|this, _, _, cx| this.open_adaptation(cx)))
                            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.open_adaptation(cx);
                                }
                            }))
                            .child("Adapt with chat"),
                    )
                    .child(div().text_size(px(13.0)).text_color(theme.text_muted)
                        .child("Refine the job, choose skills, and review an example before applying.")),
            ))
            .when_some(self.adapt_panel.clone(), |el, panel| el.child(panel))
            .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::MEDIUM).child("Responsibilities"))
            .when(description.is_none(), |el| el.child(div().text_size(px(13.0)).text_color(theme.text_muted)
                .child("Give this agent a clear job. Use chat to describe the work and the result you expect.")))
            .when_some(description, |el, description| {
                el.child(
                    div()
                        .text_size(px(14.0))
                        .line_height(px(23.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(description))
                        .child(
                            div()
                                .id("company-agent-instructions")
                                .role(gpui::Role::Button)
                                .aria_label("Read agent instructions")
                                .aria_description(if self.profile_details_open {
                                    "Expanded"
                                } else {
                                    "Collapsed"
                                })
                                .tab_index(0)
                                .mt(px(10.0))
                                .py(px(4.0))
                                .text_size(px(12.0))
                                .text_color(theme.text)
                                .cursor_pointer()
                                .focus_visible(|style| style.bg(theme.element_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.profile_details_open = !this.profile_details_open;
                                    cx.notify();
                                }))
                                .on_key_down(cx.listener(
                                    |this, event: &gpui::KeyDownEvent, _, cx| {
                                        if matches!(
                                            event.keystroke.key.as_str(),
                                            "enter" | "space" | " "
                                        ) {
                                            cx.stop_propagation();
                                            this.profile_details_open = !this.profile_details_open;
                                            cx.notify();
                                        }
                                    },
                                ))
                                .child(if self.profile_details_open {
                                    "Show less ↑"
                                } else {
                                    "Read full instructions ↓"
                                }),
                        ),
                )
            })
            .when_some(self.capabilities_panel.clone(), |el, panel| el.child(panel))
            .child(
                div().flex().flex_col().gap(px(7.0))
                    .child(div().id("company-agent-browse-full-library")
                        .role(gpui::Role::Button).aria_label("Browse full skill library").tab_index(0)
                        .px(px(13.0)).py(px(10.0)).rounded(px(7.0)).border_1().border_color(theme.border)
                        .text_size(px(13.0)).cursor_pointer()
                        .hover(|style| style.bg(theme.element_hover))
                        .focus_visible(|style| style.bg(theme.element_active))
                        .on_click(cx.listener(|this, _, _, cx| this.open_adaptation(cx)))
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                cx.stop_propagation();
                                this.open_adaptation(cx);
                            }
                        }))
                        .child("Browse full skill library"))
                    .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted)
                        .child("Explore company skills and library templates in the agent builder, then review before applying.")),
            )
            .child(
                div().flex().flex_col().gap(px(12.0)).pt(px(20.0)).border_t_1().border_color(theme.border)
                    .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::MEDIUM).child("Supervision"))
                    .child(div().flex().flex_wrap().gap(px(28.0))
                        .child(profile_fact("Status", &if agent.status == "active" { "Active".to_owned() } else { readable_label(&agent.status) }, &theme))
                        .child(profile_fact("Reports to", manager.as_deref().unwrap_or("No manager assigned"), &theme))
                        .child(profile_fact("Monthly budget", &agent.budget_monthly_cents
                            .map(|cents| format!("${} USD", format_budget_dollars(cents)))
                            .unwrap_or_else(|| "Not set".to_owned()), &theme)))
                    .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted)
                        .child("Use Edit settings to change status, manager, or budget.")),
            )
            .child(
                div().flex().flex_col().gap(px(8.0)).pt(px(20.0)).border_t_1().border_color(theme.border)
                    .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::MEDIUM).child("Access & approvals"))
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child("Account access and approval rules are managed separately from this profile. Changing instructions or skills does not grant new permissions."))
                    .child(div().text_size(px(12.0)).text_color(theme.text_muted)
                        .child("Per-agent account permissions are not available in this view.")),
            )
            .when_some(self.work_panel.clone(), |el, panel| el.child(panel))
            .into_any_element()
    }
}

fn profile_fact(label: &str, value: &str, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(label.to_owned())),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(theme.text)
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}
