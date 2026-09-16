//! Reporting relationships from the company roster, using the same profile rows.
use super::*;

impl AgentsPage {
    pub(super) fn render_reporting_lines(
        agents: &[&CompanyAgentProjection],
        roster: &CompanyAgentsProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let mut groups = std::collections::BTreeMap::<Option<String>, Vec<_>>::new();
        for agent in agents {
            groups
                .entry(agent.reports_to.clone())
                .or_default()
                .push(*agent);
        }
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .children(
                groups
                    .into_iter()
                    .enumerate()
                    .map(|(index, (manager_id, members))| {
                        let manager = manager_id.as_ref().and_then(|id| {
                            roster.agents.iter().find(|agent| &agent.agent_id == id)
                        });
                        let heading = manager
                            .map(|agent| gallery_display_name(&agent.name))
                            .unwrap_or_else(|| {
                                if manager_id.is_some() {
                                    "Manager unavailable"
                                } else {
                                    "No manager assigned"
                                }
                                .into()
                            });
                        // An unresolved manager remains a label; it cannot become an inferred target.
                        let manager_id = manager.map(|agent| agent.agent_id.clone());
                        let key_manager_id = manager_id.clone();
                        div()
                            .id(("reporting-group", index))
                            .w_full()
                            .min_w_0()
                            .child(
                                div()
                                    .id(("reporting-manager", index))
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(Theme::SPACE_MD))
                                    .px(px(Theme::SPACE_SM))
                                    .py(px(Theme::SPACE_MD))
                                    .rounded(px(Theme::CONTROL_RADIUS))
                                    .text_color(theme.text)
                                    .when(manager_id.is_some(), |el| {
                                        el.role(gpui::Role::Button)
                                            .aria_label(SharedString::from(format!(
                                                "Open manager profile and work: {heading}"
                                            )))
                                            .tab_index(0)
                                            .cursor_pointer()
                                            .hover(|style| style.bg(theme.element_hover))
                                            .focus_visible(|style| style.bg(theme.element_active))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(id) = &manager_id {
                                                    this.select_agent(id.clone(), cx);
                                                }
                                            }))
                                            .on_key_down(cx.listener(
                                                move |this, event: &gpui::KeyDownEvent, _, cx| {
                                                    if matches!(
                                                        event.keystroke.key.as_str(),
                                                        "enter" | "space" | " "
                                                    ) {
                                                        cx.stop_propagation();
                                                        if let Some(id) = &key_manager_id {
                                                            this.select_agent(id.clone(), cx);
                                                        }
                                                    }
                                                },
                                            ))
                                    })
                                    .when_some(manager, |el, agent| {
                                        el.child(avatar_element(&agent.name, 28.0))
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(14.0))
                                            .line_height(px(20.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child(SharedString::from(heading)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(theme.text_faint)
                                            .child(format!(
                                                "{} {}",
                                                members.len(),
                                                if members.len() == 1 {
                                                    "agent shown"
                                                } else {
                                                    "agents shown"
                                                }
                                            )),
                                    )
                                    .when(manager.is_some(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(theme.text_muted)
                                                .child("Profile & work →"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .ml(px(21.0))
                                    .pl(px(Theme::SPACE_LG))
                                    .border_l_1()
                                    .border_color(theme.border)
                                    .children(members.into_iter().map(|agent| {
                                        Self::render_roster_row(agent, roster, false, cx)
                                    })),
                            )
                    }),
            )
            .into_any_element()
    }
}
