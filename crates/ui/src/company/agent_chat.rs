//! Company chat shares Home's composer, including its draft, attachments,
//! provider selection, admission checks and streaming conversation handoff.

use super::*;
use crate::icons;
use gpui::{Context, Entity, Focusable, Render, Subscription, Window, div, px};

pub struct CompanyAgentChatPage {
    composer: Entity<Composer>,
    pub(super) starters: starters::Starters,
    employees: employees::Picker,
    compare: compare::Comparison,
    _composer: Subscription,
}

mod compare;
mod employees;

impl CompanyAgentChatPage {
    pub fn new(composer: Entity<Composer>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&composer, |_, _, cx| cx.notify());
        Self {
            composer,
            starters: starters::Starters::default(),
            employees: employees::Picker::new(cx),
            compare: Default::default(),
            _composer: subscription,
        }
    }

    fn draft(&self, prompt: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            composer.suggest_company_work(prompt.to_owned(), cx);
        });
        window.focus(&self.composer.focus_handle(cx), cx);
    }

    fn starters(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let prompts = self.starters.items.clone();
        div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap(px(8.0))
            .children(prompts.into_iter().enumerate().map(
                |(
                    index,
                    starters::Starter {
                        icon,
                        label,
                        prompt,
                    },
                )| {
                    let key_prompt = prompt.clone();
                    div()
                        .id(("company-chat-starter", index))
                        .debug_selector(move || format!("company-chat-starter-{index}"))
                        .role(gpui::Role::Button)
                        .aria_label(label.clone())
                        .tooltip(crate::settings::widgets::text_tooltip(prompt.clone()))
                        .max_w_full()
                        .tab_index(0)
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .py(px(8.0))
                        .px(px(13.0))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(13.0))
                        .text_color(theme.text_muted)
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.element_hover).text_color(theme.text))
                        .focus_visible(|style| {
                            style.border_color(theme.text).text_color(theme.text)
                        })
                        .on_click(
                            cx.listener(move |page, _, window, cx| page.draft(&prompt, window, cx)),
                        )
                        .on_key_down(cx.listener(
                            move |page, event: &gpui::KeyDownEvent, window, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    page.draft(&key_prompt, window, cx);
                                }
                            },
                        ))
                        .child(
                            icons::icon(icon)
                                .size(px(15.0))
                                .text_color(theme.text_muted),
                        )
                        .child(div().min_w_0().truncate().child(label))
                },
            ))
    }
}

impl Render for CompanyAgentChatPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let composer = self.composer.read(cx);
        let empty = !composer.has_draft(cx);
        let covered = composer.pickers().read(cx).covers_home_heading();
        div()
            .id("company-agent-chat")
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(8.0))
            .font_family(theme.font_sans.clone())
            .child(div().flex_1().min_h(px(16.0)))
            .child(
                div()
                    .w_full()
                    .max_w(px(crate::composer::COMPOSER_MAX_WIDTH))
                    .mx_auto()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(20.0))
                    .child(
                        div()
                            .text_center()
                            .text_size(px(26.0))
                            .line_height(px(34.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .min_w_0()
                            .flex_none()
                            .min_h(px(34.0))
                            .overflow_x_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(!covered, |el| {
                                el.child(self.starters.company.as_ref().map_or_else(
                                    || "What should we work on?".to_owned(),
                                    |name| {
                                        format!("What’s next for {}?", name.trim_end_matches('.'))
                                    },
                                ))
                            }),
                    )
                    .when(!covered && !self.employees.people.is_empty(), |el| {
                        el.child(self.employee_picker(&theme, cx))
                    })
                    .child(self.composer.clone())
                    .when(!covered, |el| el.children(self.comparison(&theme, cx)))
                    .child(
                        div()
                            .min_h(px(36.0))
                            .when(empty, |row| row.child(self.starters(&theme, cx))),
                    ),
            )
            .child(div().flex_1().min_h(px(16.0)))
            .child(div().flex_none().h(px(48.0)))
    }
}

#[cfg(test)]
#[gpui::test]
fn agent_chat_starter_prepares_an_editable_home_draft(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    cx.update(|cx| {
        gpui_base::init(cx);
        cx.set_global(Theme::default());
    });
    let (home, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new());
        let composer = cx.new(|cx| Composer::new(state.clone(), cx));
        composer.update(cx, |composer, cx| composer.prepare_company_work(cx));
        let mut home = CompanyHomePage::new(state, composer, cx);
        home.select_home_tab("home-agent-chat-tab", cx);
        home
    });
    cx.update(|window, cx| window.draw(cx).clear());
    let plan = cx
        .debug_bounds("company-chat-starter-0")
        .expect("Set priorities");
    cx.simulate_click(plan.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("company-chat-starter-0").is_none());
    home.update(cx, |home, cx| {
        home.select_home_tab("home-recent-tab", cx);
        let draft = home.composer.read(cx).input.read(cx).text();
        assert!(draft.contains("open tasks and deadlines"), "{draft}");
    });
}

#[cfg(test)]
#[gpui::test]
fn offline_home_opens_chat_and_keeps_setup_optional(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    cx.update(|cx| {
        gpui_base::init(cx);
        cx.set_global(Theme::default());
    });
    let (_, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new());
        let composer = cx.new(|cx| Composer::new(state.clone(), cx));
        composer.update(cx, |composer, cx| composer.prepare_company_work(cx));
        let mut home = CompanyHomePage::new(state, composer, cx);
        home.first_run = Some(first_run::FirstRunEvidence {
            company_id: Some("demo".into()),
            issue_code: Some("api_unavailable".into()),
            ..Default::default()
        });
        home
    });
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(
        cx.debug_bounds("company-chat-starter-0").is_some(),
        "Offline Home must open to chat"
    );
    let workspace = cx.debug_bounds("chat-open-workspace").expect("Workspace");
    cx.simulate_click(workspace.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("company-chat-starter-0").is_none());
    let back = cx
        .debug_bounds("workspace-back-to-chat")
        .expect("Back to chat");
    cx.simulate_click(back.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("company-chat-starter-0").is_some());
}

#[cfg(test)]
pub(crate) fn example_home(home: &mut CompanyHomePage, cx: &mut Context<CompanyHomePage>) {
    use company_os_viewport::{AttentionKind, project_task};
    home.first_run = Some(first_run::FirstRunEvidence {
        company_id: Some("bakery".into()),
        company_name: Some("Flour & Fig".into()),
        principal_active: true,
        ..Default::default()
    });
    home.home = Some(CompanyHomeProjection {
        schema: company_os_viewport::COMPANY_HOME_SCHEMA.into(),
        company_id: "bakery".into(),
        tasks: vec![
            project_task("bakery", "old", "Last week's payroll", "done", AttentionKind::Idle, None, None),
            project_task("bakery", "bread", "Sunday bake list", "in_progress", AttentionKind::Running, None, None),
            project_task("bakery", "order", "Flour delivery", "blocked", AttentionKind::Exception, None, None),
            project_task("another", "foreign", "Foreign task", "blocked", AttentionKind::Exception, None, None),
        ],
        goals: vec![serde_json::from_value(serde_json::json!({"companyId":"bakery","goalId":"waste","title":"Reduce waste","status":"active","cacheOnly":true})).unwrap()],
        activity: vec![], follow_ups: vec![], memory: None,
    });
    home.show_chat_home(cx);
}

#[cfg(test)]
#[gpui::test]
fn company_home_starter_uses_the_authorized_pending_work(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    cx.update(|cx| {
        gpui_base::init(cx);
        cx.set_global(Theme::default());
    });
    let (home, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new());
        let composer = cx.new(|cx| Composer::new(state.clone(), cx));
        composer.update(cx, |composer, cx| composer.prepare_company_work(cx));
        let mut home = CompanyHomePage::new(state, composer, cx);
        example_home(&mut home, cx);
        home
    });
    cx.update(|window, cx| window.draw(cx).clear());
    let starter = cx.debug_bounds("company-chat-starter-0").unwrap();
    cx.simulate_click(starter.center(), gpui::Modifiers::default());
    home.update(cx, |home, cx| {
        let draft = home.composer.read(cx).input.read(cx).text();
        assert!(
            draft.contains("Flour delivery") && draft.contains("Flour & Fig"),
            "{draft}"
        );
    });
}
