//! A local arrangement of verified work. Only references and display preferences
//! are stored on this device. Tasks and decision authority stay on the server.
use super::*;
mod context;
mod records;
mod review;
use crate::settings::{self, SavePolicy};
use company_os_viewport::{GoalProjection, TaskSessionProjection};
use context::Kind;
pub(super) use context::passage;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct DeskPreferences {
    pub(super) goal: Option<String>,
    pins: Vec<String>,
    view: View,
    kind: Kind,
    custom_kind: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
enum View {
    #[default]
    Balanced,
    Decisions,
    Progress,
}

impl View {
    fn label(self) -> &'static str {
        match self {
            Self::Balanced => "A mix of priorities",
            Self::Decisions => "Decisions waiting for me",
            Self::Progress => "Work to move forward",
        }
    }
}

#[derive(Default)]
pub(super) struct Desk {
    records: records::Records,
    review: Option<review::Review>,
    notice: Option<String>,
    pub(super) inbox: bool,
    pub(super) draft: Option<(usize, DeskPreferences)>,
    pub(super) saved: DeskPreferences,
    applied: bool,
    decisions: Option<Decisions>,
    reading: bool,
    read: Option<Task<()>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decisions {
    company_id: String,
    approvals: Vec<Approval>,
    more: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    id: String,
    action: Option<String>,
    reason: Option<String>,
    risk: Option<String>,
    run_id: Option<String>,
    task_id: Option<String>,
    expires_at: Option<String>,
}

fn business_goals(home: &CompanyHomeProjection) -> impl Iterator<Item = &GoalProjection> {
    home.goals.iter().filter(|g| {
        g.company_id == home.company_id
            && starters::business_title(&g.title)
            && matches!(
                g.status.as_str(),
                "active" | "open" | "planned" | "in_progress"
            )
    })
}

fn review(task: &TaskSessionProjection) -> bool {
    matches!(
        task.state.as_str(),
        "waiting_admin" | "requires_human" | "awaiting_approval" | "close_pending"
    ) || task.attention == company_os_viewport::AttentionKind::ApprovalRequired
}

fn work(home: &CompanyHomeProjection) -> Vec<TaskSessionProjection> {
    queue::ordered_tasks(home)
        .into_iter()
        .filter(|t| {
            t.company_id == home.company_id
                && queue::unfinished(t)
                && starters::business_title(&t.title)
                && !t.task_id.is_empty()
        })
        .collect()
}

impl DeskPreferences {
    pub(super) fn refresh(&mut self, home: &CompanyHomeProjection) {
        self.goal = self
            .goal
            .take()
            .filter(|id| business_goals(home).any(|g| g.goal_id == *id));
        let tasks = work(home);
        if !self.custom_kind {
            self.kind = Kind::detect(
                tasks
                    .iter()
                    .map(|t| t.title.as_str())
                    .chain(business_goals(home).map(|g| g.title.as_str())),
            );
        }
        self.pins
            .retain(|id| tasks.iter().any(|t| t.task_id == *id));
        self.pins.truncate(3);
    }

    pub(super) fn ordered(&self, home: &CompanyHomeProjection) -> Vec<TaskSessionProjection> {
        let mut tasks = work(home);
        tasks.sort_by_key(|task| {
            (
                self.pins
                    .iter()
                    .position(|id| id == &task.task_id)
                    .unwrap_or(3),
                match self.view {
                    View::Balanced => false,
                    View::Decisions => !review(task),
                    View::Progress => review(task),
                },
                self.goal.is_some() && self.goal != task.primary_goal_id,
            )
        });
        tasks
    }
}

fn button(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    primary: bool,
    cx: &Context<CompanyHomePage>,
    action: impl Fn(&mut CompanyHomePage, &mut Context<CompanyHomePage>) + 'static,
) -> AnyElement {
    let theme = Theme::of(cx);
    let id = id.into();
    let title = title.into();
    let cb = Rc::new(action);
    let key = cb.clone();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(gpui::Role::Button)
        .aria_label(title.clone())
        .tab_index(0)
        .px(px(13.))
        .py(px(9.))
        .rounded(px(8.))
        .text_size(px(13.))
        .bg(if primary { theme.text } else { theme.surface })
        .text_color(if primary { theme.bg } else { theme.text })
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .focus_visible(|s| s.border_1().border_color(theme.accent))
        .on_click(cx.listener(move |this, _, _, cx| cb(this, cx)))
        .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
            if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                key(this, cx);
            }
        }))
        .child(title)
        .into_any_element()
}

fn note(text: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(theme.text_muted)
        .child(text.into())
}

fn heading(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(22.))
        .line_height(px(30.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .child(text.into())
}

impl CompanyHomePage {
    pub(crate) fn in_inbox(&self) -> bool {
        self.desk.inbox
    }
    pub(crate) fn open_inbox(&mut self, cx: &mut Context<Self>) {
        self.select_home_tab("home-recent-tab", cx);
        self.task_detail = None;
        self.desk.inbox = true;
        self.desk.applied = false;
        self.read_decisions(cx);
        cx.notify();
    }

    pub(super) fn read_decisions(&mut self, cx: &mut Context<Self>) {
        if self.desk.reading {
            return;
        }
        let Some(company) = self.authorized_id().map(str::to_owned) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.desk.reading = true;
        self.desk.read = Some(cx.spawn(async move |this, cx| {
            let snapshot = engine
                .client()
                .call(methods::READ_COMPANY_INBOX, serde_json::json!({}))
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<Decisions>(v).ok())
                .filter(|v| v.company_id == company);
            let _ = this.update(cx, |page, cx| {
                if page.authorized_id() == Some(&company) {
                    page.desk.decisions = snapshot;
                    page.desk.reading = false;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn personalize(&self, choices: &mut starters::Starters) {
        let Some(home) = self
            .home
            .as_ref()
            .filter(|h| Some(h.company_id.as_str()) == self.authorized_id())
        else {
            return;
        };
        let prefs = &self.desk.saved;
        if prefs.kind != Kind::General {
            for item in &mut choices.items {
                item.prompt
                    .push_str(&format!(" {} Flag missing sources.", prefs.kind.guidance()));
            }
        }
        if prefs.pins.is_empty() && prefs.view == View::Balanced {
            return;
        }
        let Some(task) = prefs.ordered(home).into_iter().next() else {
            return;
        };
        let title = &task.title;
        let verb = if review(&task) { "Review" } else { "Next step" };
        let short: String = title.chars().take(27).collect();
        let label = format!("{verb} · {short}{}", if short == *title { "" } else { "…" });
        choices
            .items
            .retain(|s| !s.prompt.contains(&format!("{title:?}")));
        choices.items.insert(0,starters::Starter{
            icon:crate::icons::CHECKLIST,label,
            prompt:format!("For {}, summarize the current state of {title:?}. What needs my attention and what should happen next? Leave all decisions and changes to me. {}",self.company_name.as_deref().unwrap_or("this company"),prefs.kind.guidance())
        });
        choices.items.truncate(3);
    }

    pub(super) fn passport_button(&self, cx: &Context<Self>) -> AnyElement {
        button(
            "company-passport",
            "Company Passport",
            false,
            cx,
            |page, cx| {
                page.select_home_tab("home-recent-tab", cx);
                page.task_detail = None;
                page.desk.draft = Some((0, page.desk.saved.clone()));
                cx.notify();
            },
        )
    }

    pub(super) fn render_desk(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let Some(home) = self
            .home
            .as_ref()
            .filter(|h| Some(h.company_id.as_str()) == self.authorized_id())
        else {
            return div()
                .size_full()
                .pt(px(84.))
                .px(px(36.))
                .bg(theme.bg)
                .child(self.workspace_switch(true, cx))
                .child(note(
                    self.error
                        .clone()
                        .unwrap_or_else(|| "Loading company work…".into()),
                    &theme,
                ))
                .into_any_element();
        };
        let draft = self.desk.draft.as_ref();
        let content = if let Some((step, preferences)) = draft {
            self.questions(home, *step, preferences, &theme, cx)
        } else {
            self.inbox_content(home, &theme, cx)
        };
        div()
            .id("workspace-desk")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.bg)
            .text_color(theme.text)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.))
            .pb(px(42.))
            .px(px(28.))
            .child(
                div()
                    .max_w(px(788.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .justify_between()
                            .gap(px(8.))
                            .child(self.workspace_switch(true, cx))
                            .child(note(self.company_name.clone().unwrap_or_default(), &theme)),
                    )
                    .child(content),
            )
            .into_any_element()
    }

    fn inbox_content(
        &self,
        home: &CompanyHomeProjection,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tasks = self.desk.saved.ordered(home);
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(8.))
                    .child(heading("Inbox"))
                    .child(
                        div()
                            .flex()
                            .gap(px(7.))
                            .child(self.passport_button(cx))
                            .child(button("refresh-inbox", "Refresh", false, cx, |p, cx| {
                                p.read_decisions(cx);
                                p.load(cx)
                            })),
                    ),
            )
            .when(self.desk.applied, |el| {
                el.child(note("Workspace updated on this device.", theme))
            })
            .when_some(self.workspace_focus(), |el, focus| {
                el.child(note(focus, theme))
            })
            .children(self.checkin_row(cx))
            .child(self.records_panel(cx))
            .when_some(self.desk.notice.clone(), |el, n| el.child(note(n, theme)));
        if let Some(snapshot) = &self.desk.decisions {
            for a in &snapshot.approvals {
                let task_id = a.task_id.clone();
                let run = a.run_id.clone();
                let target = task_id
                    .as_deref()
                    .and_then(|id| tasks.iter().find(|t| t.task_id == id));
                let label = readable_label(a.action.as_deref().unwrap_or("approval_request"));
                let mut row = div()
                    .py(px(12.))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_size(px(15.)).child(label))
                    .when_some(target, |el, t| el.child(note(t.title.clone(), theme)))
                    .when_some(a.reason.clone(), |el, s| {
                        let reason = if s.contains("signed native-tool ceiling") {
                            "This action exceeds the permissions granted for this run.".to_string()
                        } else {
                            s
                        };
                        el.child(note(reason, theme))
                    })
                    .when_some(a.risk.clone(), |el, r| {
                        el.child(note(format!("Risk · {}", readable_label(&r)), theme))
                    })
                    .when_some(a.expires_at.clone(), |el, t| {
                        el.child(note(
                            format!("Expires {}", crate::workflow_story::display_time(&t)),
                            theme,
                        ))
                    });
                if let Some(id) = run {
                    row = row.child(button(
                        format!("review-{}", a.id),
                        "Review in workflow",
                        false,
                        cx,
                        move |_, cx| cx.emit(CompanyHomeEvent::OpenRun(id.clone())),
                    ))
                } else if let Some(id) = task_id {
                    row = row.child(button(
                        format!("review-{}", a.id),
                        "View task",
                        false,
                        cx,
                        move |p, cx| p.select_task(id.clone(), cx),
                    ))
                } else {
                    row = row.child(note("Review in the originating service.", theme))
                }
                body = body.child(row);
            }
            if snapshot.more {
                body = body.child(note("Showing the first 200 approval requests.", theme))
            }
        } else if !self.desk.reading {
            body = body.child(note(
                "Only task reviews are visible. Workflow approvals couldn’t be verified.",
                theme,
            ));
        }
        let group = |task: &TaskSessionProjection| {
            if review(task) {
                0
            } else if self.desk.saved.pins.contains(&task.task_id) {
                1
            } else if queue::needs_attention(task) {
                2
            } else {
                3
            }
        };
        for (index, title) in ["Needs your review", "Pinned", "Needs attention", "Next up"]
            .iter()
            .enumerate()
        {
            let rows: Vec<_> = tasks.iter().filter(|t| group(t) == index).collect();
            if rows.is_empty() {
                continue;
            }
            body = body.child(
                div()
                    .mt(px(12.))
                    .text_size(px(14.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(format!("{title}   {}", rows.len())),
            );
            for task in rows {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(self.task_row(task, cx))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .child(self.review_panel(task, home, cx)),
                        ),
                );
            }
        }
        if tasks.is_empty() {
            body = body.child(note(
                "No open business tasks. You can start one in chat.",
                theme,
            ));
        }
        body.into_any_element()
    }

    fn questions(
        &self,
        home: &CompanyHomeProjection,
        step: usize,
        prefs: &DeskPreferences,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tasks = prefs.ordered(home);
        let goals: Vec<_> = business_goals(home).collect();
        let focus = goals
            .iter()
            .find(|g| Some(&g.goal_id) == prefs.goal.as_ref())
            .map(|g| g.title.as_str());
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(note("Company Passport   /   Desktop preferences", theme))
                    .child(note(format!("{} of 5", step + 1), theme)),
            )
            .child(div().flex().gap(px(5.)).children((0..5).map(|n| {
                div().flex_1().h(px(3.)).rounded_full().bg(if n <= step {
                    theme.accent
                } else {
                    theme.border
                })
            })));
        let choice = |key: String,
                      title: String,
                      selected: bool,
                      change: Box<dyn Fn(&mut DeskPreferences)>| {
            let cb = Rc::new(change);
            let activate = move |page: &mut Self, cx: &mut Context<Self>| {
                if let Some((_, draft)) = &mut page.desk.draft {
                    cb(draft);
                    cx.notify()
                }
            };
            let keyboard = activate.clone();
            div()
                .id(SharedString::from(key))
                .role(gpui::Role::Button)
                .tab_index(0)
                .aria_label(format!(
                    "{}{}",
                    title,
                    if selected { " · selected" } else { "" }
                ))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(14.))
                .px(px(16.))
                .py(px(14.))
                .rounded(px(10.))
                .border_1()
                .border_color(if selected { theme.accent } else { theme.border })
                .bg(if selected {
                    theme.accent.opacity(0.08)
                } else {
                    theme.surface
                })
                .hover(|s| s.bg(theme.element_hover))
                .focus_visible(|s| s.border_color(theme.text))
                .on_click(cx.listener(move |p, _, _, cx| activate(p, cx)))
                .on_key_down(cx.listener(move |p, e: &gpui::KeyDownEvent, _, cx| {
                    if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        keyboard(p, cx)
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .child(title),
                )
                .child(
                    div()
                        .text_color(theme.accent)
                        .child(if selected { "✓" } else { "" }),
                )
        };
        match step {
            0 => {
                body=body.child(heading("Which goal should guide your workspace?"))
                    .child(note("Use the goals your team has already confirmed. You can change this anytime.",theme))
                    .child(choice("goal-any".into(),"All active goals".into(),prefs.goal.is_none(),Box::new(|d|d.goal=None)));
                for g in goals {
                    let id = g.goal_id.clone();
                    body = body.child(choice(
                        format!("goal-{id}"),
                        g.title.clone(),
                        prefs.goal.as_ref() == Some(&id),
                        Box::new(move |d| d.goal = Some(id.clone())),
                    ));
                }
            }
            1 => {
                body = body
                    .child(heading("What should stay within reach?"))
                    .child(note(
                        format!(
                            "Pin up to three tasks for Home and Workflows.   {} / 3",
                            prefs.pins.len()
                        ),
                        theme,
                    ));
                if let Some(title) = focus {
                    body = body.child(note(title.to_owned(), theme))
                }
                if tasks.is_empty() {
                    body = body.child(note(
                        "Tasks will appear here as your company adds work.",
                        theme,
                    ))
                }
                for task in tasks {
                    let id = task.task_id;
                    body = body.child(choice(
                        format!("pin-{id}"),
                        task.title,
                        prefs.pins.contains(&id),
                        Box::new(move |d| {
                            if d.pins.contains(&id) {
                                d.pins.retain(|v| v != &id)
                            } else if d.pins.len() < 3 {
                                d.pins.push(id.clone())
                            }
                        }),
                    ));
                }
            }
            2 => {
                body = body
                    .child(heading("How should your team review work?"))
                    .child(note(
                        "This changes record order, handoff fields and the questions in chat.",
                        theme,
                    ))
                    .child(choice(
                        "business-auto".into(),
                        "Use my current work".into(),
                        !prefs.custom_kind,
                        Box::new(|d| d.custom_kind = false),
                    ));
                for kind in [
                    Kind::General,
                    Kind::Property,
                    Kind::Construction,
                    Kind::Accounting,
                ] {
                    body = body.child(choice(
                        format!("business-{kind:?}"),
                        kind.name().into(),
                        prefs.custom_kind && prefs.kind == kind,
                        Box::new(move |d| {
                            d.custom_kind = true;
                            d.kind = kind
                        }),
                    ));
                }
            }
            3 => {
                body=body.child(heading("What should come first after your pins?"))
                    .child(note("This sets the order of suggestions and workflow shortcuts. Your team’s task priorities stay the same.",theme));
                for (i, view) in [View::Balanced, View::Decisions, View::Progress]
                    .into_iter()
                    .enumerate()
                {
                    body = body.child(choice(
                        format!("focus-{i}"),
                        view.label().into(),
                        view == prefs.view,
                        Box::new(move |d| d.view = view),
                    ));
                }
            }
            _ => {
                body = body
                    .child(heading("Review your workspace"))
                    .child(note(
                        format!("{} · {}", prefs.kind.name(), prefs.kind.guidance()),
                        theme,
                    ))
                    .child(note(focus.unwrap_or("All active goals").to_owned(), theme))
                    .child(div().text_size(px(15.)).child(prefs.view.label()))
                    .child(note("Your first workflow shortcuts", theme));
                for task in tasks.iter().take(3) {
                    body = body.child(
                        div()
                            .py(px(10.))
                            .border_b_1()
                            .border_color(theme.border)
                            .text_size(px(14.))
                            .child(task.title.clone()),
                    )
                }
                body=body.child(note("Applies to this company on this device. No tasks, permissions or messages will change.",theme));
            }
        }
        body.child(
            div()
                .mt(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .child(button(
                    "desk-previous",
                    if step == 0 { "Cancel" } else { "Back" },
                    false,
                    cx,
                    |p, cx| {
                        if let Some((n, _)) = &mut p.desk.draft
                            && *n > 0
                        {
                            *n -= 1;
                            cx.notify()
                        } else {
                            p.show_chat_home(cx)
                        }
                    },
                ))
                .child(button(
                    "desk-continue",
                    if step == 4 {
                        "Apply workspace"
                    } else {
                        "Continue"
                    },
                    true,
                    cx,
                    |p, cx| {
                        let Some((n, draft)) = &mut p.desk.draft else {
                            return;
                        };
                        if *n < 4 {
                            if let Some(home) = &p.home {
                                draft.refresh(home);
                            }
                            *n += 1;
                            cx.notify();
                            return;
                        }
                        let Some(home) = p.home.as_ref() else { return };
                        let id = home.company_id.clone();
                        draft.refresh(home);
                        let saved = draft.clone();
                        if p.authorized_id() != Some(id.as_str()) {
                            return;
                        }
                        settings::update(SavePolicy::Immediate, cx, |s| {
                            s.company_desks.insert(id, saved.clone());
                        });
                        p.work_goal = saved.goal.clone();
                        p.desk.saved = saved;
                        p.desk.records = Default::default();
                        p.refresh_starters(cx);
                        p.open_inbox(cx);
                        p.desk.applied = true;
                        cx.emit(CompanyHomeEvent::WorkspaceUpdated);
                    },
                )),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use company_os_viewport::{AttentionKind, project_task};
    #[test]
    fn desk_adapts_when_pinned_work_finishes_or_changes_company() {
        let mut home = CompanyHomeProjection {
            schema: company_os_viewport::COMPANY_HOME_SCHEMA.into(),
            company_id: "studio".into(),
            goals: vec![],
            tasks: vec![],
            activity: vec![],
            follow_ups: vec![],
            memory: None,
        };
        for (company, id, state) in [
            ("studio", "approval", "waiting_admin"),
            ("studio", "bookings", "open"),
            ("other", "private", "open"),
        ] {
            home.tasks.push(project_task(
                company,
                id,
                id,
                state,
                AttentionKind::Idle,
                None,
                None,
            ));
        }
        let mut prefs = DeskPreferences {
            pins: vec!["private".into(), "bookings".into()],
            ..Default::default()
        };
        prefs.refresh(&home);
        assert_eq!(prefs.ordered(&home)[0].title, "bookings");
        assert_eq!(prefs.ordered(&home).len(), 2);
        home.tasks[1].state = "done".into();
        prefs.refresh(&home);
        assert!(prefs.pins.is_empty());
        assert_eq!(prefs.ordered(&home)[0].title, "approval");
    }
}
