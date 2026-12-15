//! Employee routing is separate from file mentions in the model composer.
//! Choosing a person opens their governed room. The original draft stays home.
use super::*;

pub(super) struct Picker {
    home: Option<gpui::WeakEntity<CompanyHomePage>>,
    pub(super) people: Vec<CompanyAgentProjection>,
    search: Entity<ComposerInput>,
    open: bool,
    checkin: Option<CheckIn>,
    saved: bool,
    active: usize,
    scroll: gpui::ScrollHandle,
    _search_events: Subscription,
}

impl Picker {
    pub(super) fn new(cx: &mut Context<CompanyAgentChatPage>) -> Self {
        let search = cx.new(|cx| {
            ComposerInput::new("Search by name, @handle or role…", cx)
                .with_single_line()
                .with_accessibility_role(gpui::Role::SearchInput)
        });
        let events = cx.subscribe(&search, |page, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                page.employees.active = 0;
                page.employees.scroll.scroll_to_item(0);
                cx.notify();
            }
        });
        Self {
            home: None,
            people: Vec::new(),
            search,
            open: false,
            checkin: None,
            saved: false,
            active: 0,
            scroll: gpui::ScrollHandle::new(),
            _search_events: events,
        }
    }

    fn matches<'a>(&'a self, cx: &gpui::App) -> Vec<&'a CompanyAgentProjection> {
        let query = self
            .search
            .read(cx)
            .text()
            .trim()
            .trim_start_matches('@')
            .to_lowercase();
        self.people
            .iter()
            .filter(|agent| {
                [&agent.name, &agent.role]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
                    || agent
                        .title
                        .as_ref()
                        .is_some_and(|s| s.to_lowercase().contains(&query))
                    || BotChatSeed::from_agent(agent).handle.contains(&query)
            })
            .collect()
    }
}

fn available(agent: &CompanyAgentProjection, company: &str) -> bool {
    agent.company_id == company
        && agent.status == "active"
        && !agent.agent_id.trim().is_empty()
        && !agent.name.trim().is_empty()
        && agent
            .adapter_type
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

impl CompanyAgentChatPage {
    pub(in crate::company) fn set_workspace(
        &mut self,
        home: gpui::WeakEntity<CompanyHomePage>,
        company: Option<&str>,
        roster: Option<&CompanyAgentsProjection>,
        starters: starters::Starters,
        cx: &mut Context<Self>,
    ) {
        self.compare.set_scope(company);
        self.employees.home = Some(home);
        let people: Vec<_> = roster
            .filter(|r| Some(r.company_id.as_str()) == company)
            .into_iter()
            .flat_map(|r| r.agents.iter().filter(move |a| available(a, &r.company_id)))
            .cloned()
            .collect();
        if people != self.employees.people {
            self.employees.people = people;
            self.employees.open = false;
            self.employees.checkin = None;
            self.employees.saved = false;
            self.employees
                .search
                .update(cx, |input, cx| input.set_text("", cx));
            cx.notify();
        }
        if self.starters != starters {
            self.starters = starters;
            cx.notify();
        }
    }

    fn toggle_employees(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = &mut self.employees;
        picker.open = !picker.open;
        picker.checkin = None;
        picker.saved = false;
        picker.active = 0;
        picker.scroll = gpui::ScrollHandle::new();
        picker.search.update(cx, |input, cx| input.set_text("", cx));
        let focus = if picker.open {
            picker.search.focus_handle(cx)
        } else {
            self.composer.focus_handle(cx)
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    fn open_employee(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(home) = self.employees.home.clone() else {
            return;
        };
        let Some(agent) = self.employees.people.iter().find(|a| a.agent_id == id) else {
            return;
        };
        let company = agent.company_id.clone();
        let id = agent.agent_id.clone();
        self.employees.open = false;
        cx.notify();
        // The parent refreshes this view on navigation. Release our borrow first.
        cx.defer(move |cx| {
            let _ = home.update(cx, |page, cx| {
                if page.authorized_id() != Some(company.as_str()) {
                    return;
                }
                let Some(agent) = page
                    .roster
                    .as_ref()
                    .filter(|r| r.company_id == company)
                    .and_then(|r| {
                        r.agents
                            .iter()
                            .find(|a| a.agent_id == id && available(a, &company))
                    })
                else {
                    return;
                };
                page.open_bot_chat(BotChatSeed::from_agent(agent), cx);
            });
        });
    }

    fn employee_keys(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.toggle_employees(window, cx);
        } else if self.employees.search.focus_handle(cx).is_focused(window) {
            let matches = self.employees.matches(cx);
            let count = matches.len();
            match key {
                "up" | "down" if count > 0 => {
                    let delta = if key == "up" { count - 1 } else { 1 };
                    self.employees.active = (self.employees.active + delta) % count;
                    self.employees.scroll.scroll_to_item(self.employees.active);
                    cx.notify();
                }
                "enter" => {
                    if let Some(agent) = matches.get(self.employees.active) {
                        let id = agent.agent_id.clone();
                        self.open_employee(&id, cx);
                    }
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
    }

    fn checkin_editor(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::company::checkins::action;
        let mut draft = self.employees.checkin.clone()?;
        let home = self.employees.home.as_ref()?.upgrade()?;
        let page = home.read(cx);
        let company = page.authorized_id()?.to_owned();
        let agent = self
            .employees
            .people
            .iter()
            .find(|a| a.agent_id == draft.agent_id && available(a, &company))?;
        let tasks = page.workflow_tasks();
        if draft
            .task_id
            .as_ref()
            .is_some_and(|id| !tasks.iter().any(|t| t.0 == *id))
        {
            draft.task_id = None;
        }
        let next_task = draft
            .task_id
            .as_ref()
            .and_then(|id| tasks.iter().position(|t| &t.0 == id))
            .map_or(0, |index| index + 1);
        let title = draft
            .task_id
            .as_ref()
            .and_then(|id| tasks.iter().find(|t| &t.0 == id))
            .map(|t| t.1.to_owned())
            .unwrap_or_else(|| "Review priorities".to_owned());
        let next = tasks.get(next_task).map(|t| t.0.clone());
        let replacing = crate::settings::current(cx)
            .company_checkins
            .contains_key(&company);
        draft.advance(Local::now().naive_local());
        let next_at = draft.describe();
        let controls = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(6.))
            .child(action(
                "checkin-daily",
                if draft.monday { "Daily" } else { "✓ Daily" },
                cx,
                |view, cx| {
                    if let Some(c) = &mut view.employees.checkin {
                        c.monday = false;
                        cx.notify();
                    }
                },
            ))
            .child(action(
                "checkin-weekly",
                if draft.monday {
                    "✓ Mondays"
                } else {
                    "Mondays"
                },
                cx,
                |view, cx| {
                    if let Some(c) = &mut view.employees.checkin {
                        c.monday = true;
                        cx.notify();
                    }
                },
            ))
            .child(action("checkin-earlier", "−1h", cx, |view, cx| {
                if let Some(c) = &mut view.employees.checkin {
                    c.hour = (c.hour + 23) % 24;
                    cx.notify();
                }
            }))
            .child(format!("{:02}:00", draft.hour))
            .child(action("checkin-later", "+1h", cx, |view, cx| {
                if let Some(c) = &mut view.employees.checkin {
                    c.hour = (c.hour + 1) % 24;
                    cx.notify();
                }
            }));
        let confirm = action(
            "checkin-save",
            if replacing {
                "Replace check-in"
            } else {
                "Save check-in"
            },
            cx,
            move |view, cx| {
                let Some(home) = view.employees.home.as_ref().and_then(|h| h.upgrade()) else {
                    return;
                };
                if home.read(cx).authorized_id() != Some(company.as_str()) {
                    return;
                }
                let mut saved = draft.clone();
                saved.advance(Local::now().naive_local());
                saved.save(company.clone(), cx);
                view.employees.checkin = None;
                view.employees.open = false;
                view.employees.saved = true;
                cx.notify();
            },
        );
        Some(div().id("employee-checkin-editor").flex().flex_col().gap(px(12.)).p(px(16.))
            .rounded(px(12.)).bg(theme.surface_card).border_1().border_color(theme.border)
            .text_size(px(14.)).text_color(theme.text)
            .child(format!("Check in with {}",agent.name))
            .child(div().flex().items_center().gap(px(10.))
                .child(div().flex_1().min_w_0().child(title))
                .when(!tasks.is_empty(),|el|el.child(action("checkin-task","Next task",cx,move |view,cx| {
                    if let Some(c) = &mut view.employees.checkin { c.task_id = next.clone(); cx.notify(); }
                }))))
            .child(controls)
            .child(next_at)
            .child(div().text_color(theme.text_muted).text_size(px(13.)).child("Appears in Inbox on this device at local time. Open the conversation yourself. Nothing sends automatically."))
            .child(div().flex().items_center().gap(px(8.)).child(confirm)
                .child(action("checkin-back","Back",cx,|view,cx| {view.employees.checkin=None;cx.notify();})))
            .into_any_element())
    }

    pub(super) fn employee_picker(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(editor) = self.checkin_editor(theme, cx) {
            return editor;
        }
        let toggle = div()
            .id("company-employee-picker")
            .debug_selector(|| "company-employee-picker".to_string())
            .role(gpui::Role::Button)
            .tab_index(0)
            .cursor_pointer()
            .aria_label(if self.employees.open {
                "Close employee search"
            } else {
                "Chat with an employee"
            })
            .px(px(12.))
            .py(px(8.))
            .text_size(px(13.))
            .text_color(theme.text_muted)
            .rounded(px(8.))
            .hover(|s| s.bg(theme.element_hover).text_color(theme.text))
            .focus_visible(|s| s.bg(theme.element_hover).text_color(theme.text))
            .on_click(cx.listener(|page, _, w, cx| page.toggle_employees(w, cx)))
            .on_key_down(cx.listener(|page, e: &gpui::KeyDownEvent, w, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    page.toggle_employees(w, cx);
                }
            }))
            .child(if self.employees.open {
                "Cancel"
            } else {
                "@  Chat with an employee"
            });
        if !self.employees.open {
            return div()
                .flex()
                .justify_center()
                .items_center()
                .when(self.employees.saved, |el| {
                    el.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.success)
                            .child("Check-in saved to Inbox"),
                    )
                })
                .child(toggle)
                .into_any_element();
        }
        let people = self.employees.matches(cx);
        let mut rows = div()
            .id("company-employee-rows")
            .max_h(px(208.))
            .overflow_y_scroll()
            .track_scroll(&self.employees.scroll)
            .when(people.is_empty(), |el| {
                el.child(div().p(px(12.)).child("No matching employees"))
            });
        for (i, person) in people.into_iter().enumerate() {
            let id = person.agent_id.clone();
            let key_id = id.clone();
            let title = person
                .title
                .as_ref()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(&person.role);
            let label = format!("Open chat with {} · {title}", person.name);
            let target = person.agent_id.clone();
            let schedule = crate::company::checkins::action(
                ("employee-checkin", i),
                "Check-in",
                cx,
                move |view, cx| {
                    view.employees.checkin = Some(CheckIn::new(target.clone()));
                    cx.notify();
                },
            );
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id(("employee-choice", i))
                            .flex_1()
                            .min_w_0()
                            .debug_selector(move || format!("employee-choice-{i}"))
                            .role(gpui::Role::Button)
                            .aria_label(label)
                            .tab_index(0)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(7.))
                            .when(i == self.employees.active, |el| {
                                el.bg(theme.accent.opacity(0.12))
                            })
                            .hover(|s| s.bg(theme.element_hover))
                            .focus_visible(|s| s.border_1().border_color(theme.accent))
                            .on_click(
                                cx.listener(move |page, _, _, cx| page.open_employee(&id, cx)),
                            )
                            .on_key_down(cx.listener(move |page, e: &gpui::KeyDownEvent, _, cx| {
                                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    page.open_employee(&key_id, cx);
                                }
                            }))
                            .child(agent_groups::bot_avatar_element(&person.name, 28.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.text)
                                    .child(person.name.clone()),
                            )
                            .child(div().min_w_0().truncate().child(title.clone())),
                    )
                    .child(schedule),
            );
        }
        div()
            .id("employee-search")
            .p(px(8.))
            .rounded(px(12.))
            .border_1()
            .border_color(theme.border)
            .text_size(px(13.))
            .text_color(theme.text_muted)
            .bg(theme.surface_card)
            .capture_key_down(cx.listener(Self::employee_keys))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(10.))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(self.employees.search.clone()),
                    )
                    .child(toggle),
            )
            .child(rows)
            .child(
                div()
                    .p(px(10.))
                    .text_size(px(12.))
                    .child("Opens a conversation or creates one. Your draft stays here."),
            )
            .into_any_element()
    }
}

#[cfg(test)]
#[gpui::test]
fn employee_picker_limits_rooms_to_active_company_and_preserves_draft(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::AppContext as _;
    cx.update(|cx| {
        gpui_base::init(cx);
        cx.set_global(Theme::default());
    });
    let (home, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new());
        let composer = cx.new(|cx| Composer::new(state.clone(), cx));
        composer.update(cx, |c, cx| {
            c.prepare_company_work(cx);
            c.suggest_company_work("Keep this draft".into(), cx);
        });
        let mut home = CompanyHomePage::new(state, composer, cx);
        example_home(&mut home, cx);
        let employee = |company: &str, status: &str, name: &str| CompanyAgentProjection {
            company_id: company.into(),
            agent_id: name.into(),
            name: name.into(),
            role: "Baker".into(),
            status: status.into(),
            adapter_type: Some("local".into()),
            title: None,
            briefing: None,
            reports_to: None,
            budget_monthly_cents: None,
            sort_order: 0,
            skill_refs: vec![],
        };
        home.roster = Some(CompanyAgentsProjection {
            schema: company_os_viewport::COMPANY_AGENTS_SCHEMA.into(),
            company_id: "bakery".into(),
            agents: vec![
                employee("bakery", "active", "June"),
                employee("bakery", "paused", "Inactive"),
                employee("foreign", "active", "Other"),
            ],
        });
        home.refresh_starters(cx);
        home
    });
    cx.update(|window, cx| window.draw(cx).clear());
    let toggle = cx
        .debug_bounds("company-employee-picker")
        .expect("Employee picker");
    cx.simulate_click(toggle.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("employee-choice-0").is_some());
    assert!(
        cx.debug_bounds("employee-choice-1").is_none(),
        "Only active employees in this company should be offered"
    );
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("employee-choice-0").is_none());
    home.update(cx, |home, cx| {
        assert_eq!(
            home.composer.read(cx).input.read(cx).text(),
            "Keep this draft"
        );
        home.roster = None;
        home.refresh_starters(cx);
    });
    cx.update(|window, cx| window.draw(cx).clear());
    assert!(cx.debug_bounds("company-employee-picker").is_none());
}
