//! Native, tenant-bound Company OS AgentChat.
//!
//! A message here starts a governed Company OS chat on the harness and model
//! picked in Zeron's model picker, exactly like a new chat from the composer:
//! the Company OS harness runs on the governed OMP runtime, so every model OMP
//! offers (subscription, local, OpenRouter) is available. Admission, the
//! `zeron_selected` model binding, Company OS tools, and receipts all come
//! from that shared run pipeline; this page owns no second transport.

use super::*;

use gpui::{Context, Entity, Focusable, Render, SharedString, Subscription, Window, div, px};

/// Navigation the page asks its host for; the Bots roster lives in its own
/// home tab rather than inside this page.
pub enum CompanyAgentChatEvent {
    OpenBots,
}

impl gpui::EventEmitter<CompanyAgentChatEvent> for CompanyAgentChatPage {}

/// The general-purpose Company AgentChat surface: a picker plus an input that
/// launches into the shell's normal streaming chat view.
pub struct CompanyAgentChatPage {
    composer: Entity<Composer>,
    input: Entity<ComposerInput>,
    _input: Subscription,
    _submit: Subscription,
    _composer: Subscription,
}

impl CompanyAgentChatPage {
    pub fn new(composer: Entity<Composer>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| ComposerInput::new("Message Company OS…", cx));
        let input_observation = cx.observe(&input, |_, _, cx| cx.notify());
        let composer_observation = cx.observe(&composer, |_, _, cx| cx.notify());
        let submit = cx.subscribe(&input, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.send(cx);
            }
        });
        Self {
            composer,
            input,
            _input: input_observation,
            _submit: submit,
            _composer: composer_observation,
        }
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let prompt = self.input.read(cx).text().trim().to_owned();
        if prompt.is_empty() {
            return;
        }
        self.composer
            .update(cx, |composer, cx| composer.send_company_work(prompt, cx));
        // The composer restores nothing into this input; clear it only once
        // the send was accepted so a refused send keeps the draft.
        if self.composer.read(cx).failure.is_none() {
            self.input.update(cx, |input, cx| input.set_text("", cx));
        }
        cx.notify();
    }
}

impl Render for CompanyAgentChatPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let back = div()
            .id("company-agent-chat-back")
            .role(gpui::Role::Button)
            .aria_label("Back to Bots")
            .tab_index(0)
            .size(px(36.0))
            .flex_none()
            .rounded_full()
            .bg(theme.surface_card)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyAgentChatEvent::OpenBots)))
            .child(
                crate::icons::icon(crate::icons::ARROW_LEFT)
                    .size(px(18.0))
                    .text_color(theme.text_muted),
            );
        let title = "Company AgentChat";
        let header = div()
            .w_full()
            .px(px(6.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(back)
            .child(
                div().flex_1().min_w_0().flex().justify_center().child(
                    div()
                        .max_w(px(440.0))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(14.0))
                        .py(px(4.0))
                        .rounded_full()
                        .bg(theme.surface_card)
                        .child(super::agent_groups::bot_avatar_element(
                            "Company AgentChat",
                            28.0,
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(16.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        ),
                ),
            )
            // Balances the back button so the title stays centred.
            .child(div().size(px(36.0)).flex_none());
        let input_focus = self.input.clone();
        let can_send = !self.input.read(cx).text().trim().is_empty();
        let send = div()
            .id("company-agent-chat-send")
            .role(gpui::Role::Button)
            .aria_label("Send to Company AgentChat")
            .tab_index(if can_send { 0 } else { -1 })
            .size(px(34.0))
            .flex_none()
            .rounded_full()
            .bg(theme.text)
            .text_color(theme.bg)
            .flex()
            .items_center()
            .justify_center()
            .when(can_send, |button| {
                button
                    .cursor_pointer()
                    .hover(|style| style.opacity(0.86))
                    .on_click(cx.listener(|page, _, _, cx| page.send(cx)))
            })
            .when(!can_send, |button| button.opacity(0.5))
            .child(
                crate::icons::icon(crate::icons::ARROW_UP)
                    .size(px(18.0))
                    .text_color(theme.bg),
            );
        let input_row = div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(8.0))
                    .child(self.input.clone())
                    .cursor(gpui::CursorStyle::IBeam)
                    .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                        window.focus(&input_focus.focus_handle(cx), cx);
                    }),
            )
            .child(send);
        // The same picker entity the shell composer uses, so a pick here is
        // the pick the governed run is admitted with.
        let pickers = self.composer.read(cx).pickers().clone();
        let composer = div()
            .w_full()
            .max_w(px(super::agent_groups::CHAT_COLUMN_MAX_WIDTH))
            .mx_auto()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .px(px(6.0))
            .py(px(6.0))
            .rounded(px(24.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card)
            .child(input_row)
            .child(div().px(px(4.0)).child(pickers));
        let failure = self.composer.read(cx).failure.clone();
        div()
            .id("company-agent-chat")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .pt(px(6.0))
            .font_family(theme.font_mono.clone())
            .child(header)
            .child(
                div()
                    .w_full()
                    .pt(px(18.0))
                    .pb(px(20.0))
                    .text_center()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child("You · Company OS"),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(16.0))
                    .text_center()
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .child(
                        "Ask Company OS to plan, investigate, or carry work forward. \
                         Pick any model below; the conversation opens as a governed Company OS chat.",
                    ),
            )
            .when_some(failure, |root, failure| {
                root.child(
                    div()
                        .w_full()
                        .pb(px(8.0))
                        .text_center()
                        .text_size(px(12.0))
                        .text_color(theme.danger)
                        .child(failure),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .justify_center()
                    .px(px(16.0))
                    .pb(px(12.0))
                    .child(composer),
            )
            .into_any_element()
    }
}
