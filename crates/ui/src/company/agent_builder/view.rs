//! Familiar Home composer; the builder adds questions and a reviewable blueprint.
use super::*;
use crate::composer::company_chrome;
use gpui::{Focusable, FontWeight};

impl AgentBuilderPanel {
    pub(super) fn control(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        action: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .tab_index(if enabled { 0 } else { -1 })
            .px(px(13.0))
            .py(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme.border)
            .text_size(px(13.0))
            .text_color(theme.text)
            .when(!enabled, |e| e.opacity(0.4))
            .when(enabled, |e| {
                e.cursor_pointer()
                    .hover(|s| s.bg(theme.element_hover))
                    .focus_visible(|s| s.bg(theme.element_active))
                    .on_click(cx.listener(move |p, _, _, cx| action(p, cx)))
                    .on_key_down(cx.listener(move |p, e: &KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            action(p, cx);
                        }
                    }))
            })
            .child(label)
            .into_any_element()
    }
    fn composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let input = self.request.clone();
        let can_send = matches!(self.busy, None | Some(Operation::Save))
            && self.context.is_some()
            && !self.request.read(cx).text().trim().is_empty();
        let send = company_chrome::send_circle(&theme)
            .id("agent-builder-send")
            .role(Role::Button)
            .aria_label("Send to agent builder")
            .tab_index(if can_send { 0 } else { -1 })
            .when(!can_send, |e| e.opacity(0.35))
            .when(can_send, |e| {
                e.cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .focus_visible(|s| s.border_2().border_color(theme.text_muted))
                    .on_click(cx.listener(|p, _, _, cx| p.send(cx)))
                    .on_key_down(cx.listener(|p, e: &KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            p.send(cx);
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
                        window.focus(&input.focus_handle(cx), cx)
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
                            .child(match self.busy {
                                Some(Operation::Load | Operation::Recover) => {
                                    "Opening your design…"
                                }
                                Some(Operation::Save) => "Saving draft…",
                                Some(Operation::Chat) => "Thinking through the job…",
                                Some(Operation::Preview) => "Preparing an example…",
                                Some(Operation::Apply) => "Applying reviewed design…",
                                None if self.dirty => "Draft has unsaved edits",
                                None => "Agent builder",
                            }),
                    )
                    .child(div().flex_1())
                    .child(send),
            )
            .into_any_element()
    }
    fn messages(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let messages = self
            .context
            .as_ref()
            .map(|c| c.session.messages.clone())
            .unwrap_or_default();
        div()
            .id("agent-builder-messages")
            .max_h(px(400.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(24.0))
            .children(messages.into_iter().map(|message| {
                if message.role == "user" {
                    div().w_full().flex().justify_end().child(
                        div()
                            .max_w(gpui::relative(0.8))
                            .bg(crate::theme::user_bubble_bg())
                            .rounded(px(Theme::BUBBLE_RADIUS))
                            .px(px(16.0))
                            .py(px(10.0))
                            .text_size(px(14.0))
                            .line_height(px(22.0))
                            .child(message.content),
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
                                .child("Agent builder"),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .line_height(px(22.0))
                                .child(message.content),
                        )
                }
            }))
            .into_any_element()
    }
    fn starters(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let prompts = [
            (
                "Customer follow-ups",
                "Help me design an agent to track customer requests and prepare follow-ups. Ask me what a good result looks like.",
            ),
            (
                "Reports and research",
                "Help me design an agent for reports and research. Ask about the audience, sources, and cadence.",
            ),
            (
                "Improve this agent",
                "Help me clarify this agent's responsibilities, choose useful skills, and decide when it should ask me.",
            ),
        ];
        div()
            .flex()
            .flex_wrap()
            .gap(px(8.0))
            .children(
                prompts
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, prompt))| {
                        let input = self.request.clone();
                        let key_input = input.clone();
                        div()
                            .id(("agent-builder-starter", index))
                            .role(Role::Button)
                            .aria_label(label)
                            .tab_index(0)
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(16.0))
                            .border_1()
                            .border_color(theme.border)
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.element_hover))
                            .focus_visible(|s| s.bg(theme.element_active))
                            .on_click(move |_, window, cx| {
                                input.update(cx, |i, cx| i.set_text(prompt, cx));
                                window.focus(&input.focus_handle(cx), cx);
                            })
                            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    key_input.update(cx, |i, cx| i.set_text(prompt, cx));
                                    window.focus(&key_input.focus_handle(cx), cx);
                                }
                            })
                            .child(label)
                    }),
            )
            .into_any_element()
    }
}
impl Render for AgentBuilderPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let empty = self
            .context
            .as_ref()
            .is_none_or(|c| c.session.messages.is_empty());
        let applied = self
            .context
            .as_ref()
            .is_some_and(|c| c.session.applied_agent_id.is_some());
        let questions = self
            .context
            .as_ref()
            .map(|c| c.session.questions.clone())
            .unwrap_or_default();
        div().id("company-agent-builder").max_w(px(920.0)).mx_auto().flex().flex_col().gap(px(18.0)).text_color(theme.text)
            .child(div().flex().justify_between().items_center()
                .child(self.control("agent-builder-back", "← All agents", true, |_, cx| cx.emit(AgentBuilderEvent::Close), cx))
                .child(self.control("agent-builder-discard", if self.context.as_ref().is_some_and(|c| c.session.applied_agent_id.is_some()) { if self.agent_id.is_none() { "Start another agent" } else { "Start another change" } } else { "Discard & start fresh" }, self.busy.is_none() && self.context.is_some(), |p, cx| p.load(true, cx), cx)))
            .child(div().text_size(px(27.0)).font_weight(FontWeight::MEDIUM).child(if self.agent_id.is_some() { "Shape how your agent works" } else { "What would you like help with?" }))
            .child(div().text_size(px(14.0)).line_height(px(22.0)).text_color(theme.text_muted).child("Talk through the job, choose skills, and try an example. Review the full design before creating or updating your agent."))
            .when(!empty, |e| e.child(self.messages(cx)))
            .when(!questions.is_empty(), |e| e.child(div().flex().flex_col().gap(px(9.0)).p(px(16.0)).border_l_2().border_color(theme.border_strong)
                .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).child("A few details to settle"))
                .children(questions.into_iter().map(|q| div().text_size(px(14.0)).line_height(px(22.0)).child(q)))))
            .when_some(self.error.clone(), |e, error| e.child(div().text_size(px(13.0)).text_color(theme.danger).child(error)))
            .when_some(self.notice.clone(), |e, notice| e.child(div().text_size(px(13.0)).text_color(theme.success).child(notice)))
            .when(!applied, |e| e.child(self.composer(cx)))
            .when(!applied && empty && self.context.is_some(), |e| e.child(self.starters(cx)))
            .when(self.error.is_some() && self.context.is_some(), |e| e.child(self.control("agent-builder-reload", "Reload saved session (keep my edits)", self.busy.is_none(), Self::recover, cx)))
            .when(self.error.is_some() && self.context.is_some(), |e| e.child(self.control("agent-builder-use-saved", "Replace local edits with saved draft", self.busy.is_none(), |p, cx| p.load(false, cx), cx)))
            .when(self.dirty && self.error.is_none(), |e| e.child(self.control("agent-builder-save-draft", "Save draft", self.busy.is_none(), Self::save, cx)))
            .when(self.error.is_some(), |e| e.child(self.control("agent-builder-retry-save", if self.context.is_some() { "Retry saving draft" } else { "Retry opening builder" }, self.busy.is_none(), |p, cx| { if p.context.is_some() { p.save(cx); } else { p.load(false, cx); } }, cx)))
            .when(!applied && self.context.as_ref().is_some_and(|c| c.session.draft.is_some()), |e| e.child(self.review(cx)))
            .when(applied, |e| e.child(div().p(px(20.0)).rounded(px(10.0)).border_1().border_color(theme.border).flex().flex_col().gap(px(10.0))
                .child(div().text_size(px(18.0)).font_weight(FontWeight::MEDIUM).child("Your agent design is saved"))
                .child(div().text_size(px(13.0)).line_height(px(21.0)).text_color(theme.text_muted).child("Return to All agents to manage its work and permissions, or start another design above."))))
    }
}
