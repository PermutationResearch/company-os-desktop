//! Home's composer chrome and transcript rhythm, with agent-specific drafts.

use super::*;
use crate::composer::company_chrome;
use gpui::Focusable;

impl AgentAdaptPanel {
    fn render_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let busy = self.generating || self.saving;
        let can_send = !busy && !self.request.read(cx).text().trim().is_empty();
        let focus_input = self.request.clone();
        let send = company_chrome::send_circle(&theme)
            .id("agent-adaptation-send")
            .role(Role::Button)
            .aria_label(if self.generating {
                "Preparing proposal"
            } else {
                "Send to agent designer"
            })
            .tab_index(if can_send { 0 } else { -1 })
            .when(!can_send, |el| el.opacity(0.35))
            .when(can_send, |el| {
                el.cursor_pointer()
                    .hover(|style| style.opacity(0.85))
                    .focus_visible(|style| style.border_2().border_color(theme.text_muted))
                    .on_click(cx.listener(|panel, _, _, cx| panel.send(cx)))
                    .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            panel.send(cx);
                        }
                    }))
            })
            .child(
                crate::icons::icon(crate::icons::ARROW_UP)
                    .size(px(14.0))
                    .text_color(theme.bg),
            );

        company_chrome::surface(&theme)
            .min_h(px(152.0))
            .relative()
            .flex()
            .flex_col()
            .child(
                company_chrome::input_region()
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&focus_input.focus_handle(cx), cx);
                    })
                    .child(self.request.clone()),
            )
            .child(
                company_chrome::actions_row()
                    .child(
                        div()
                            .pl(px(8.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(if self.generating {
                                "Preparing proposal…"
                            } else if self.saving {
                                "Applying instructions…"
                            } else {
                                "Agent designer"
                            }),
                    )
                    .child(div().flex_1())
                    .child(send),
            )
            .into_any_element()
    }

    fn render_starters(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let starters = [
            (
                "Clarify the job",
                "Help me make this agent's job clearer. Ask me about the outcome I want, then propose focused responsibilities while preserving its existing purpose.",
            ),
            (
                "Define deliverables",
                "Help me define what this agent should deliver. Ask me about the format and cadence I need, then propose clear instructions.",
            ),
            (
                "When to ask me",
                "Help me define when this agent should ask me for guidance. Ask about the decisions I want to review, then propose instructions that preserve existing approval rules.",
            ),
        ];
        div()
            .flex()
            .flex_wrap()
            .gap(px(8.0))
            .children(
                starters
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, prompt))| {
                        let input = self.request.clone();
                        let key_input = input.clone();
                        div()
                            .id(("agent-adaptation-starter", index))
                            .role(Role::Button)
                            .aria_label(SharedString::from(format!("Draft request: {label}")))
                            .tab_index(0)
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(16.0))
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.element_active))
                            .focus_visible(|style| style.bg(theme.element_active))
                            .on_click(move |_, window, cx| {
                                input.update(cx, |input, cx| input.set_text(prompt, cx));
                                window.focus(&input.focus_handle(cx), cx);
                            })
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    key_input.update(cx, |input, cx| input.set_text(prompt, cx));
                                    window.focus(&key_input.focus_handle(cx), cx);
                                }
                            })
                            .child(label)
                    }),
            )
            .into_any_element()
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .id("agent-adaptation-messages")
            .max_h(px(340.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .children(self.messages.iter().map(|message| {
                let text = SharedString::from(message.content.clone());
                if message.role == "user" {
                    div().w_full().flex().justify_end().child(
                        div()
                            .min_w_0()
                            .max_w(gpui::relative(0.8))
                            .bg(crate::theme::user_bubble_bg())
                            .rounded(px(Theme::BUBBLE_RADIUS))
                            .px(px(16.0))
                            .py(px(10.0))
                            .text_size(px(14.0))
                            .line_height(px(22.0))
                            .text_color(theme.text)
                            .child(text),
                    )
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child("Agent designer"),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .line_height(px(22.0))
                                .text_color(theme.text)
                                .child(text),
                        )
                }
            }))
            .into_any_element()
    }

    fn render_review(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div().flex().flex_col().gap(px(12.0)).pt(px(20.0)).border_t_1().border_color(theme.border)
            .child(div().text_size(px(16.0)).font_weight(FontWeight::MEDIUM).child("Review proposed changes"))
            .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("Only the job title and instructions will change. You can edit the proposal below."))
            .child(div().flex().flex_wrap().gap(px(20.0))
                .child(div().flex_1().min_w(px(240.0)).flex().flex_col().gap(px(10.0))
                    .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child("Current"))
                    .child(div().text_size(px(14.0)).child(SharedString::from(self.base.title.clone().unwrap_or_else(|| "No job title".into()))))
                    .child(div().id("agent-current-instructions").max_h(px(230.0)).overflow_y_scroll().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child(SharedString::from(self.base.briefing.clone().unwrap_or_else(|| "No instructions saved.".into())))))
                .child(div().flex_1().min_w(px(240.0)).flex().flex_col().gap(px(10.0))
                    .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).child("Proposed"))
                    .child(super::super::AgentsPage::input_well(&theme, 38.0, self.title.clone(), cx))
                    .child(super::super::AgentsPage::input_well(&theme, 230.0, self.briefing.clone(), cx))))
            .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
                .child("Instructions guide behavior. They do not grant account access or replace enforced approval rules."))
            .when(self.proposal_current, |el| el.child(self.control("agent-adaptation-apply", if self.saving { "Applying…" } else { "Apply reviewed instructions" }, Self::apply, true, cx)))
            .when(!self.proposal_current, |el| el.child(div().text_size(px(13.0)).text_color(theme.text_muted).child("Previous draft retained. Continue the chat to prepare an updated proposal before applying.")))
            .into_any_element()
    }
}

impl Render for AgentAdaptPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let busy = self.generating || self.saving;
        let show_starters =
            !busy && self.messages.is_empty() && self.request.read(cx).text().trim().is_empty();
        div()
            .id("agent-adaptation-chat")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(24.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child("How should this agent work?"),
            )
            .child(
                div()
                    .mb(px(8.0))
                    .text_size(px(13.0))
                    .line_height(px(20.0))
                    .text_color(theme.text_muted)
                    .child("Describe a change. Review the draft before applying it."),
            )
            .when(!self.messages.is_empty(), |el| {
                el.child(self.render_messages(cx))
            })
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .when_some(self.notice.clone(), |el, notice| {
                el.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(20.0))
                        .text_color(theme.success)
                        .child(notice),
                )
            })
            .child(self.render_composer(cx))
            .when(show_starters, |el| el.child(self.render_starters(cx)))
            .when(
                !busy && (!self.messages.is_empty() || self.error.is_some()),
                |el| {
                    el.child(div().flex().justify_end().child(self.control(
                        "agent-adaptation-reset",
                        "Discard chat & start fresh",
                        Self::reset,
                        false,
                        cx,
                    )))
                },
            )
            .when(self.proposal.is_some(), |el| {
                el.child(self.render_review(cx))
            })
    }
}
