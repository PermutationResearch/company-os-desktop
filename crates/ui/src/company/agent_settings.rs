//! Focused direct settings for a company agent. Mutations use the existing
//! governed save/delete paths; this view owns no separate configuration.

use super::*;
use gpui::{FontWeight, KeyDownEvent, Role};

#[derive(Clone)]
enum SettingsAction {
    Back,
    Adapt,
    Status(&'static str),
    Manager(Option<String>),
    ToggleManager,
    Save,
    ToggleRemoval,
    Delete,
    CancelDelete,
}

impl AgentsPage {
    fn settings_action(&mut self, action: SettingsAction, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        match action {
            SettingsAction::Back => self.profile_editing = false,
            SettingsAction::Adapt => self.open_adaptation(cx),
            SettingsAction::Status(status) => self.status_draft = Some(status.to_owned()),
            SettingsAction::Manager(manager) => {
                self.reports_draft = Some(manager);
                self.reports_open = false;
            }
            SettingsAction::ToggleManager => self.reports_open = !self.reports_open,
            SettingsAction::Save => self.save(cx),
            SettingsAction::ToggleRemoval => {
                self.removal_open = !self.removal_open;
                self.delete_armed = false;
            }
            SettingsAction::Delete => self.delete(cx),
            SettingsAction::CancelDelete => self.delete_armed = false,
        }
        cx.notify();
    }

    fn settings_button(
        &self,
        id: String,
        label: String,
        action: SettingsAction,
        emphasized: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let key_action = action.clone();
        let disabled = self.saving;
        let destructive = matches!(action, SettingsAction::Delete);
        div()
            .id(SharedString::from(id))
            .role(Role::Button)
            .aria_label(SharedString::from(label.clone()))
            .tab_index(if disabled { -1 } else { 0 })
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(6.0))
            .text_size(px(13.0))
            .bg(if destructive {
                theme.danger.opacity(0.12)
            } else if emphasized {
                theme.solid
            } else {
                theme.element_hover
            })
            .text_color(if disabled {
                theme.text_faint
            } else if destructive {
                theme.danger
            } else if emphasized {
                theme.on_solid
            } else {
                theme.text
            })
            .when(!disabled, |el| el.cursor_pointer())
            .hover(|style| style.border_color(theme.border_strong))
            .border_1()
            .border_color(theme.border)
            .focus_visible(|style| style.border_color(theme.text_muted))
            .on_click(cx.listener(move |page, _, _, cx| {
                if !disabled {
                    page.settings_action(action.clone(), cx);
                }
            }))
            .on_key_down(cx.listener(move |page, event: &KeyDownEvent, _, cx| {
                if !disabled && matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    page.settings_action(key_action.clone(), cx);
                }
            }))
            .child(SharedString::from(label))
            .into_any_element()
    }

    pub(super) fn render_agent_settings(
        &mut self,
        agent: &CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let effective_status = self.status_draft.as_deref().unwrap_or(&agent.status);
        let effective_manager = self.reports_draft.as_ref().unwrap_or(&agent.reports_to);
        let roster: Vec<(String, String)> = self
            .agents
            .as_ref()
            .map(|roster| {
                roster
                    .agents
                    .iter()
                    .filter(|candidate| candidate.agent_id != agent.agent_id)
                    .map(|candidate| {
                        (
                            candidate.agent_id.clone(),
                            gallery_display_name(&candidate.name),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let manager_label = effective_manager
            .as_deref()
            .map(|id| {
                roster
                    .iter()
                    .find(|(candidate_id, _)| candidate_id == id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| id.to_owned())
            })
            .unwrap_or_else(|| "No manager".to_owned());
        let status_buttons: Vec<AnyElement> = ["active", "paused"]
            .into_iter()
            .map(|status| {
                self.settings_button(
                    format!("agent-status-{status}"),
                    format!(
                        "{}{}",
                        if effective_status == status {
                            "✓ "
                        } else {
                            ""
                        },
                        if status == "active" {
                            "Active".to_owned()
                        } else {
                            readable_label(status)
                        }
                    ),
                    SettingsAction::Status(status),
                    false,
                    cx,
                )
            })
            .collect();
        let manager_options = self.reports_open.then(|| {
            div()
                .id("agent-manager-options")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .max_h(px(220.0))
                .overflow_y_scroll()
                .child(self.settings_button(
                    "agent-manager-none".into(),
                    "No manager".into(),
                    SettingsAction::Manager(None),
                    false,
                    cx,
                ))
                .children(roster.iter().map(|(id, name)| {
                    self.settings_button(
                        format!("agent-manager-{id}"),
                        name.clone(),
                        SettingsAction::Manager(Some(id.clone())),
                        false,
                        cx,
                    )
                }))
        });

        div().w_full().max_w(px(880.0)).mx_auto().flex().flex_col().gap(px(24.0)).text_color(theme.text)
            .child(div().flex().items_center().justify_between().gap(px(12.0))
                .child(self.settings_button("company-agents-back".into(), "← Agent profile".into(), SettingsAction::Back, false, cx))
                .child(self.settings_button("company-settings-adapt".into(), "Adapt with chat".into(), SettingsAction::Adapt, true, cx)))
            .child(div().flex().items_center().gap(px(14.0))
                .child(avatar_element(&agent.name, 48.0))
                .child(div().flex().flex_col().gap(px(4.0))
                    .child(div().text_size(px(22.0)).font_weight(FontWeight::MEDIUM).child(SharedString::from(gallery_display_name(&agent.name))))
                    .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("Agent settings"))))
            .child(div().flex().flex_col().gap(px(12.0))
                .child(settings_heading("Role & responsibilities", &theme))
                .child(settings_label("Job title", &theme))
                .child(Self::input_well(&theme, 40.0, self.title_input.clone(), cx))
                .child(settings_label("Instructions", &theme))
                .child(Self::input_well(&theme, 150.0, self.briefing_input.clone(), cx))
                .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted)
                    .child("Describe the job, the result to deliver, and when to ask you. For example: review maintenance requests, prepare a daily follow-up list, and flag missing details.")))
            .child(div().flex().flex_col().gap(px(14.0)).pt(px(20.0)).border_t_1().border_color(theme.border)
                .child(settings_heading("Supervision", &theme))
                .child(div().flex().flex_wrap().items_start().gap(px(24.0))
                    .child(div().w(px(180.0)).flex().flex_col().gap(px(8.0))
                        .child(settings_label("Monthly budget · USD", &theme))
                        .child(Self::input_well(&theme, 40.0, self.budget_input.clone(), cx))
                        .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Optional. Clear to remove.")))
                    .child(div().flex().flex_col().gap(px(8.0))
                        .child(settings_label("Status", &theme))
                        .child(div().flex().gap(px(6.0)).children(status_buttons))
                        .when(!matches!(effective_status, "active" | "paused"), |el| el.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                            .child(SharedString::from(format!("Current: {}", readable_label(effective_status)))))))
                    .child(div().min_w(px(210.0)).flex_1().flex().flex_col().gap(px(8.0))
                        .child(settings_label("Reports to", &theme))
                        .child(self.settings_button("agent-manager-toggle".into(), format!("{manager_label} {}", if self.reports_open { "↑" } else { "↓" }), SettingsAction::ToggleManager, false, cx))
                        .when_some(manager_options, |el, options| el.child(options))))
                .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted)
                    .child("These settings do not connect accounts or change approval permissions.")))
            .child(div().flex().flex_col().gap(px(10.0))
                .child(div().flex().items_center().gap(px(12.0))
                    .child(self.settings_button("company-agent-save".into(), if self.saving { "Saving…" } else { "Save changes" }.into(), SettingsAction::Save, true, cx))
                    .child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Changes apply when you save.")))
                .when_some(self.save_notice.clone(), |el, notice| el.child(div().text_size(px(13.0)).text_color(theme.success).child(notice)))
                .when_some(self.save_error.clone(), |el, error| el.child(div().text_size(px(13.0)).line_height(px(19.0)).text_color(theme.danger).child(error))))
            .child(div().flex().flex_col().gap(px(12.0)).pt(px(18.0)).border_t_1().border_color(theme.border)
                .child(self.settings_button("company-agent-removal-toggle".into(), if self.removal_open { "Remove agent ↑" } else { "Remove agent ↓" }.into(), SettingsAction::ToggleRemoval, false, cx))
                .when(self.removal_open, |el| el
                    .child(div().text_size(px(12.0)).line_height(px(19.0)).text_color(theme.text_muted)
                        .child("Permanently remove this agent. Your company must keep an active owner or admin. To keep the agent, change its status to Paused instead."))
                    .child(div().flex().flex_wrap().gap(px(8.0))
                        .child(self.settings_button("company-agent-delete".into(), if self.delete_armed { "Confirm permanent deletion" } else { "Delete agent" }.into(), SettingsAction::Delete, false, cx))
                        .when(self.delete_armed, |el| el.child(self.settings_button("company-agent-delete-cancel".into(), "Cancel deletion".into(), SettingsAction::CancelDelete, false, cx))))))
            .into_any_element()
    }
}

fn settings_heading(label: &str, theme: &Theme) -> AnyElement {
    div()
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text)
        .child(SharedString::from(label.to_owned()))
        .into_any_element()
}

fn settings_label(label: &str, theme: &Theme) -> AnyElement {
    div()
        .text_size(px(12.0))
        .text_color(theme.text_muted)
        .child(SharedString::from(label.to_owned()))
        .into_any_element()
}
