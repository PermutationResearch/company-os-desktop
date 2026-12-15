//! One device-local reminder per company. The schedule can only surface in Inbox.
//! No timer creates work or sends a message.
use super::*;
use crate::settings;
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckIn {
    pub(super) agent_id: String,
    pub(super) task_id: Option<String>,
    pub(super) monday: bool,
    pub(super) hour: u8,
    next_date: NaiveDate,
}

impl CheckIn {
    pub(super) fn new(agent_id: String) -> Self {
        Self {
            agent_id,
            task_id: None,
            monday: false,
            hour: 9,
            next_date: Local::now().date_naive(),
        }
    }

    pub(super) fn advance(&mut self, now: NaiveDateTime) {
        let mut date = now.date();
        if now.hour() >= u32::from(self.hour) {
            date += chrono::Duration::days(1);
        }
        if self.monday {
            date +=
                chrono::Duration::days((7 - i64::from(date.weekday().num_days_from_monday())) % 7);
        }
        self.next_date = date;
    }

    fn due(&self, now: NaiveDateTime) -> bool {
        now.date() > self.next_date
            || (now.date() == self.next_date && now.hour() >= u32::from(self.hour))
    }

    pub(super) fn describe(&self) -> String {
        format!(
            "{} · {} {:02}:00 local",
            if self.monday { "Mondays" } else { "Daily" },
            self.next_date.format("%a, %b %-d"),
            self.hour
        )
    }

    pub(super) fn save(self, company: String, cx: &mut gpui::App) {
        settings::update(settings::SavePolicy::Immediate, cx, |prefs| {
            prefs.company_checkins.insert(company, self);
        });
        cx.refresh_windows();
    }
}

pub(super) fn action<T: 'static>(
    id: impl Into<gpui::ElementId>,
    label: impl Into<String>,
    cx: &mut Context<T>,
    handle: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> AnyElement {
    let label = label.into();
    let theme = Theme::of(cx).clone();
    let activate = Rc::new(handle);
    let key = activate.clone();
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .tab_index(0)
        .cursor_pointer()
        .px(px(10.))
        .py(px(8.))
        .rounded(px(7.))
        .text_size(px(13.))
        .text_color(theme.text)
        .bg(theme.surface)
        .hover(|s| s.bg(theme.element_hover))
        .focus_visible(|s| s.border_1().border_color(theme.accent))
        .on_click(cx.listener(move |view, _, _, cx| activate(view, cx)))
        .on_key_down(cx.listener(move |view, e: &gpui::KeyDownEvent, _, cx| {
            if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                key(view, cx);
            }
        }))
        .child(label)
        .into_any_element()
}

impl CompanyHomePage {
    pub(crate) fn checkin_due(&self, cx: &gpui::App) -> bool {
        self.authorized_id().is_some_and(|id| {
            settings::current(cx)
                .company_checkins
                .get(id)
                .is_some_and(|c| c.due(Local::now().naive_local()))
        })
    }

    fn checkin_agent(&self, id: &str) -> Option<BotChatSeed> {
        let company = self.authorized_id()?;
        self.roster
            .as_ref()
            .filter(|r| r.company_id == company)?
            .agents
            .iter()
            .find(|a| {
                a.company_id == company
                    && a.agent_id == id
                    && a.status == "active"
                    && a.adapter_type
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
            })
            .map(BotChatSeed::from_agent)
    }

    pub(super) fn checkin_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let company = self.authorized_id()?.to_owned();
        let reminder = settings::current(cx)
            .company_checkins
            .get(&company)?
            .clone();
        let due = reminder.due(Local::now().naive_local());
        let employee = self.checkin_agent(&reminder.agent_id);
        let name = employee
            .as_ref()
            .map(|a| a.name.as_str())
            .unwrap_or("Employee unavailable");
        let title = reminder
            .task_id
            .as_ref()
            .map(|id| {
                self.home
                    .as_ref()
                    .and_then(|h| {
                        h.tasks
                            .iter()
                            .find(|t| t.company_id == company && t.task_id == *id)
                    })
                    .map(|t| t.title.as_str())
                    .unwrap_or("Task unavailable")
            })
            .unwrap_or("Review priorities");
        let theme = Theme::of(cx).clone();
        let mut buttons = div().flex().flex_wrap().gap(px(6.));
        if due {
            if employee.is_some() {
                let owner = company.clone();
                let id = reminder.agent_id.clone();
                buttons =
                    buttons.child(action("checkin-open", "Open chat", cx, move |view, cx| {
                        if view.authorized_id() == Some(&owner)
                            && let Some(agent) = view.checkin_agent(&id)
                        {
                            view.open_bot_chat(agent, cx);
                        }
                    }));
            }
            let owner = company.clone();
            let current = reminder.clone();
            buttons = buttons.child(action(
                "checkin-reviewed",
                "Mark reviewed",
                cx,
                move |view, cx| {
                    if view.authorized_id() == Some(&owner) {
                        let mut next = current.clone();
                        next.advance(Local::now().naive_local());
                        next.save(owner.clone(), cx);
                        cx.notify();
                    }
                },
            ));
        }
        let stop = company.clone();
        buttons = buttons.child(action(
            "checkin-cancel",
            "Cancel check-in",
            cx,
            move |view, cx| {
                if view.authorized_id() == Some(&stop) {
                    settings::update(settings::SavePolicy::Immediate, cx, |prefs| {
                        prefs.company_checkins.remove(&stop);
                    });
                    cx.refresh_windows();
                    cx.notify();
                }
            },
        ));
        Some(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .py(px(12.))
                .text_size(px(14.))
                .text_color(theme.text)
                .child(format!(
                    "{} · {name}",
                    if due { "Check-in due" } else { "Next check-in" }
                ))
                .child(div().truncate().child(title.to_owned()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.text_muted)
                        .child(reminder.describe()),
                )
                .child(buttons)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_review_advances_past_the_current_slot_in_local_time() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 14)
            .unwrap()
            .and_hms_opt(9, 0, 0)
            .unwrap();
        assert_eq!(now.weekday(), chrono::Weekday::Mon);
        let mut schedule = CheckIn::new("a".into());
        schedule.advance(now - chrono::Duration::minutes(1));
        assert!(schedule.due(now));
        schedule.advance(now);
        assert!(!schedule.due(now));
        assert!(schedule.due(now + chrono::Duration::days(1)));
        schedule.monday = true;
        schedule.advance(now);
        assert!(!schedule.due(now + chrono::Duration::days(6)));
        assert!(schedule.due(now + chrono::Duration::days(7)));
    }
}
