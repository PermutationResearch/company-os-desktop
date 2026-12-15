//! The markdown registry is process-wide for copying across virtualized rows.
//! Offer Ask only for a drag started and finished in this shell and destination.
use super::*;
use crate::markdown::selection;

pub(super) struct SelectionAsk {
    key: String,
    route: Route,
    company: Option<String>,
    chat: Option<String>,
    right: Option<RightSurface>,
    ready: Option<(Point<Pixels>, String)>,
}

impl SelectionAsk {
    fn current(&self, shell: &Shell, cx: &App) -> bool {
        self.route == shell.route
            && self.company == shell.company_scope
            && self.chat == shell.state.read(cx).selected_chat
            && self.right.is_none_or(|origin| {
                shell.right_pane_open(cx) && shell.resolved_right_active(cx) == origin
            })
            && !shell.overlay_owns_keyboard(cx)
    }
}

impl Shell {
    pub(super) fn begin_selection_ask(&mut self, cx: &mut Context<Self>) {
        if !selection::is_dragging()
            || matches!(self.route, Route::Settings(_))
            || (self.route != Route::Chat && self.company_scope.is_none())
        {
            return;
        }
        let Some(key) = selection::anchor_key() else {
            return;
        };
        let right = (self.navigation_focus.right_was_focused && self.right_pane_open(cx))
            .then(|| self.resolved_right_active(cx));
        self.selection_ask = Some(SelectionAsk {
            key,
            route: self.route,
            company: self.company_scope.clone(),
            chat: self.state.read(cx).selected_chat.clone(),
            right,
            ready: None,
        });
    }

    pub(super) fn finish_selection_ask(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(ask) = self.selection_ask.as_ref() else {
            return;
        };
        if ask.ready.is_some() {
            return;
        }
        let mut ask = self.selection_ask.take().unwrap();
        if !ask.current(self, cx) || selection::anchor_key().as_ref() != Some(&ask.key) {
            return;
        }
        let Some(text) = selection::selected_text().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        ask.ready = Some((at, text));
        self.selection_ask = Some(ask);
        cx.notify();
    }

    fn ask_in_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self.selection_ask.take() else {
            return;
        };
        cx.notify();
        if !ask.current(self, cx) {
            return;
        }
        let Some((_, quote)) = ask.ready else { return };
        selection::clear_if_owner(&ask.key);
        let composer = if let Some(RightSurface::SideChat(id)) = ask.right {
            let Some(chat) = self.side_chats.get(&id) else {
                return;
            };
            chat.composer.clone()
        } else {
            if self.right_pane_expanded {
                self.toggle_right_pane_expand(cx);
            }
            if self.route != Route::Chat {
                self.open_company_home(cx);
            }
            self.composer.clone()
        };
        composer.update(cx, |composer, cx| composer.ask_about_selection(&quote, cx));
        let focus = composer.focus_handle(cx);
        window.on_next_frame(move |window, cx| window.focus(&focus, cx));
    }

    pub(super) fn selection_ask_button(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ask = self.selection_ask.as_ref()?;
        if !ask.current(self, cx) {
            self.selection_ask = None;
            return None;
        }
        let (at, _) = ask.ready.as_ref()?;
        let theme = Theme::of(cx).for_popup();
        let button = div()
            .id("ask-about-selection")
            .debug_selector(|| "ask-about-selection".into())
            .role(gpui::Role::Button)
            .aria_label("Ask about selection in chat")
            .tab_index(0)
            .occlude()
            .cursor_pointer()
            .flex()
            .items_center()
            .h(px(32.))
            .px(px(12.))
            .rounded_full()
            .shadow_md()
            .bg(theme.text)
            .text_color(theme.bg)
            .text_size(px(13.))
            .hover(|el| el.opacity(0.9))
            .focus_visible(|el| el.border_1().border_color(theme.accent))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.selection_ask = None;
                cx.notify();
            }))
            .on_click(cx.listener(|this, _, window, cx| this.ask_in_chat(window, cx)))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.ask_in_chat(window, cx);
                }
            }))
            .child("Ask in chat");
        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(gpui::point(at.x, at.y - px(12.)))
                    .anchor(gpui::Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(8.))
                    .child(button),
            )
            .into_any_element(),
        )
    }
}
