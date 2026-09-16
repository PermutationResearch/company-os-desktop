//! Company workforce: a quiet roster with direct access to profiles and work.
use super::*;
use crate::workflow_story::readable_label;

#[derive(Clone, Copy)]
enum WorkforceControl {
    Add,
    Refresh,
    Filter(Option<&'static str>),
    View(bool),
}

impl AgentsPage {
    fn activate_workforce_control(&mut self, control: WorkforceControl, cx: &mut Context<Self>) {
        match control {
            WorkforceControl::Add => self.open_create(cx),
            WorkforceControl::Refresh => self.load(cx),
            WorkforceControl::Filter(filter) => {
                self.filter = filter;
                cx.notify();
            }
            WorkforceControl::View(reporting) => {
                self.reporting_view = reporting;
                cx.notify();
            }
        }
    }

    fn workforce_control(
        &self,
        id: &'static str,
        label: &'static str,
        control: WorkforceControl,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        let primary = matches!(control, WorkforceControl::Add);
        let (text, bg, hover, border) = (
            if primary { theme.on_solid } else { theme.text },
            if primary {
                theme.solid
            } else if selected {
                theme.element_active
            } else {
                theme.bg
            },
            if primary {
                theme.solid.opacity(0.85)
            } else {
                theme.element_hover
            },
            theme.border_strong,
        );
        div()
            .id(id)
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_description(if selected { "Selected" } else { label })
            .tab_index(0)
            .min_h(px(36.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .rounded(px(Theme::CONTROL_RADIUS))
            .border_1()
            .border_color(if primary || selected { border } else { bg })
            .bg(bg)
            .text_color(text)
            .text_size(px(13.0))
            .font_weight(if primary || selected {
                gpui::FontWeight::MEDIUM
            } else {
                gpui::FontWeight::NORMAL
            })
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .focus_visible(move |style| style.border_color(border).bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.activate_workforce_control(control, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.activate_workforce_control(control, cx);
                }
            }))
            .child(label)
            .into_any_element()
    }

    /// A single entry point preserves the selected agent's editor and work-panel lifecycle.
    pub(super) fn render_roster_row(
        agent: &CompanyAgentProjection,
        roster: &CompanyAgentsProjection,
        show_manager: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let agent_id = agent.agent_id.clone();
        let key_agent_id = agent_id.clone();
        let name = gallery_display_name(&agent.name);
        let role = agent
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| readable_label(&agent.role));
        let manager = agent.reports_to.as_deref().map(|id| {
            roster
                .agents
                .iter()
                .find(|candidate| candidate.agent_id == id)
                .map(|candidate| gallery_display_name(&candidate.name))
                .unwrap_or_else(|| "Manager unavailable".into())
        });
        // An active roster member is available; this does not mean a run is in progress.
        let status = if agent.status == "active" {
            "Active".to_owned()
        } else {
            readable_label(&agent.status)
        };
        let tone = match agent.status.as_str() {
            "active" => theme.success,
            "paused" => theme.text_faint,
            _ => theme.text_muted,
        };
        div()
            .id(SharedString::from(format!(
                "company-agent-{}",
                agent.agent_id
            )))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!(
                "Open profile and recent work: {name}, {role}, {status}"
            )))
            .tab_index(0)
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(Theme::SPACE_LG))
            .px(px(Theme::SPACE_SM))
            .py(px(Theme::SPACE_LG))
            .border_b_1()
            .border_color(theme.border)
            .text_color(theme.text)
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .focus_visible(|style| {
                style
                    .bg(theme.element_hover)
                    .border_color(theme.border_strong)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select_agent(agent_id.clone(), cx)))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.select_agent(key_agent_id.clone(), cx);
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.0))
                    .flex()
                    .items_center()
                    .gap(px(Theme::SPACE_MD))
                    .child(avatar_element(&agent.name, 36.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .line_height(px(20.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(SharedString::from(name)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .line_height(px(19.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(role)),
                            ),
                    ),
            )
            .when(show_manager && manager.is_some(), |el| {
                el.child(
                    div()
                        .w(px(164.0))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_faint)
                                .child("Reports to"),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(19.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(manager.unwrap_or_default())),
                        ),
                )
            })
            .child(
                div()
                    .w(px(96.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(div().size(px(5.0)).flex_none().rounded_full().bg(tone))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(status)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .ml_auto()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("View agent →"),
            )
            .into_any_element()
    }

    fn render_roster(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let query = self.search_input.read(cx).text().to_owned();
        let roster = self.agents.clone();
        let all = roster.as_ref().map(gallery_agents).unwrap_or_default();
        let visible: Vec<_> = all
            .iter()
            .filter(|agent| self.filter.is_none_or(|status| agent.status == status))
            .filter(|agent| agent_matches_query(agent, &query))
            .collect();
        let count = visible.len();
        let filtered = self.filter.is_some() || !query.trim().is_empty();
        let roster_view = roster.as_ref().map(|roster| {
            if self.reporting_view {
                Self::render_reporting_lines(&visible, roster, cx)
            } else {
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .children(
                        visible
                            .iter()
                            .map(|agent| Self::render_roster_row(agent, roster, true, cx)),
                    )
                    .into_any_element()
            }
        });
        let count_label = if roster.is_some() {
            if filtered {
                format!("{count} of {} agents", all.len())
            } else {
                format!(
                    "{} {}",
                    all.len(),
                    if all.len() == 1 { "agent" } else { "agents" }
                )
            }
        } else if self.error.is_some() {
            "Roster unavailable".into()
        } else {
            "Loading agents…".into()
        };
        div().w_full().min_w_0().flex().flex_col().gap(px(Theme::SPACE_LG))
            .child(
                div().flex().flex_wrap().items_center().justify_between().gap(px(Theme::SPACE_LG))
                    .child(div().flex().flex_col().gap(px(6.0))
                        .child(div().text_size(px(28.0)).line_height(px(34.0))
                            .font_weight(gpui::FontWeight::MEDIUM).child("Agents"))
                        .child(div().text_size(px(13.0)).text_color(theme.text_muted)
                            .child("Your team, their responsibilities, and their recent work.")))
                    .child(self.workforce_control("company-agent-new", "Add agent", WorkforceControl::Add, false, cx))
            )
            .child(
                div().flex().flex_wrap().items_center().gap(px(Theme::SPACE_MD))
                    .child(
                        div().flex_1().min_w(px(240.0)).min_h(px(40.0))
                            .px(px(Theme::SPACE_MD)).py(px(7.0))
                            .rounded(px(Theme::CONTROL_RADIUS)).border_1().border_color(theme.border)
                            .bg(theme.input_bg).child(self.search_input.clone())
                    )
                    .child(self.workforce_control("company-agents-refresh", "Refresh", WorkforceControl::Refresh, false, cx))
            )
            .child(
                div().flex().flex_wrap().items_center().justify_between().gap(px(Theme::SPACE_MD))
                    .child(div().flex().flex_wrap().items_center().gap(px(4.0))
                        .children([
                            ("agent-filter-all", "All", None),
                            ("agent-filter-active", "Active", Some("active")),
                            ("agent-filter-paused", "Paused", Some("paused")),
                        ].into_iter().map(|(id, label, filter)| {
                            self.workforce_control(id, label, WorkforceControl::Filter(filter), self.filter == filter, cx)
                        })))
                    .child(div().flex().items_center().gap(px(4.0))
                        .child(self.workforce_control("agent-view-roster", "Roster", WorkforceControl::View(false), !self.reporting_view, cx))
                        .child(self.workforce_control("agent-view-reporting", "Reporting", WorkforceControl::View(true), self.reporting_view, cx)))
            )
            .child(
                div().flex().items_center().justify_between().gap(px(Theme::SPACE_MD))
                    .pb(px(Theme::SPACE_MD)).border_b_1().border_color(theme.border)
                    .text_size(px(12.0)).text_color(theme.text_faint)
                    .child(SharedString::from(count_label))
                    .child(if self.reporting_view { "Grouped by manager" } else { "Select an agent to continue" })
            )
            .when(self.error.is_some(), |el| {
                el.child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.danger)
                    .child(if roster.is_some() {
                        "Could not refresh the roster. Showing the last received agents; try Refresh again."
                    } else {
                        "Could not load your agents. Choose Refresh to try again."
                    }))
            })
            .when_some(self.save_notice.clone(), |el, notice| {
                el.child(div().text_size(px(13.0)).text_color(theme.text_muted).child(notice))
            })
            .when_some(self.save_error.clone(), |el, error| {
                el.child(div().text_size(px(13.0)).text_color(theme.danger).child(error))
            })
            .when_some(roster_view, |el, view| el.child(view))
            .when(roster.is_some() && count == 0 && self.error.is_none(), |el| {
                el.child(div().py(px(24.0)).flex().flex_col().gap(px(6.0))
                    .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::MEDIUM)
                        .child(if all.is_empty() { "Build your team" } else { "No matching agents" }))
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child(if all.is_empty() {
                            "Add an agent to define its responsibilities and follow its work here."
                        } else {
                            "Try another search or select All to see the rest of your team."
                        })))
            })
            .into_any_element()
    }
}

impl Render for AgentsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let editing = self.selected_agent();
        let body = if let Some(panel) = self.adapt_panel.clone() {
            div().child(panel).into_any_element()
        } else if self.creating {
            self.render_create(cx)
        } else if let Some(agent) = editing.as_ref() {
            self.render_editor(agent, cx)
        } else {
            self.render_roster(cx)
        };
        let compact = f32::from(window.viewport_size().width) < 1000.0;
        div()
            .id("company-os-agents")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.bg)
            .text_color(theme.text)
            .font_family(theme.font_sans.clone())
            .pt(px(Theme::TITLEBAR_HEIGHT + 24.0))
            .pb(px(36.0))
            .px(px(if compact { Theme::SPACE_LG } else { 28.0 }))
            .child(div().max_w(px(1080.0)).mx_auto().child(body))
    }
}
