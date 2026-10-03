//! A compact, read-only view of recurring human decision choices.
//!
//! This page is deliberately not a policy editor. It makes repeated choices
//! inspectable in the same native workspace where the decisions are made, but
//! leaves evaluation, promotion, and any future policy change to their own
//! governed flows.

use chrono::{DateTime, Local};
use gpui::{AnyElement, Context, Entity, Render, SharedString, Task, Window, div, prelude::*, px};
use zeron_rpc::{
    COMPANY_RECURRING_OVERRIDES_ACCESS_DENIED, CompanyRecurringOverrideOccurrence,
    CompanyRecurringOverridePattern, CompanyRecurringOverridesProjection, methods,
};

use crate::state::AppState;
use crate::theme::Theme;

/// Native read-only projection of repeated enacted human choices.
pub struct LessonsPage {
    state: Entity<AppState>,
    lessons: Option<CompanyRecurringOverridesProjection>,
    expanded_pattern: Option<String>,
    error: Option<SharedString>,
    access_denied: bool,
    loading: bool,
    load_task: Option<Task<()>>,
}

impl LessonsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            state,
            lessons: None,
            expanded_pattern: None,
            error: None,
            access_denied: false,
            loading: false,
            load_task: None,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.access_denied = false;
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error =
                Some("Company OS is not connected yet. Retry when it is available.".into());
            cx.notify();
            return;
        };

        self.loading = true;
        self.error = None;
        let task = cx.spawn(async move |this, cx| {
            let mut result = None;
            for attempt in 0..4 {
                let read = engine
                    .client()
                    .call(
                        methods::READ_COMPANY_RECURRING_OVERRIDES,
                        serde_json::json!({}),
                    )
                    .await
                    .and_then(|value| {
                        serde_json::from_value::<CompanyRecurringOverridesProjection>(value)
                            .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                    });
                let connection_unavailable = matches!(
                    &read,
                    Err(zeron_rpc::RpcError::Failed(message))
                        if message.contains("Could not connect to Company OS while reading decision evidence")
                );
                result = Some(read);
                if !connection_unavailable || attempt == 3 {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1 << attempt))
                    .await;
                if this.update(cx, |_, _| {}).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result.expect("decision evidence read attempts always run") {
                    Ok(lessons) => page.lessons = Some(lessons),
                    Err(error)
                        if error.to_string() == COMPANY_RECURRING_OVERRIDES_ACCESS_DENIED =>
                    {
                        page.access_denied = true;
                    }
                    Err(error) => page.error = Some(SharedString::from(error.to_string())),
                }
                cx.notify();
            });
        });
        self.load_task = Some(task);
        cx.notify();
    }

    fn toggle_pattern(&mut self, id: String, cx: &mut Context<Self>) {
        if self.expanded_pattern.as_deref() == Some(id.as_str()) {
            self.expanded_pattern = None;
        } else {
            self.expanded_pattern = Some(id);
        }
        cx.notify();
    }

    fn render_occurrence(
        occurrence: &CompanyRecurringOverrideOccurrence,
        theme: &Theme,
    ) -> AnyElement {
        let evidence = if occurrence.has_mature_outcome_evidence {
            "Mature outcome evidence attached"
        } else {
            "Outcome evidence pending"
        };
        div()
            .id(SharedString::from(format!(
                "company-lesson-decision-{}",
                occurrence.episode_id
            )))
            .p(px(12.0))
            .rounded(px(8.0))
            .bg(theme.surface_card)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(occurrence.question.clone())),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(occurrence.reason.clone())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_faint)
                            .child(SharedString::from(format_opened_at(&occurrence.opened_at))),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(evidence),
                    ),
            )
            .into_any_element()
    }

    fn render_pattern(
        &self,
        pattern: &CompanyRecurringOverridePattern,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.expanded_pattern.as_deref() == Some(pattern.id.as_str());
        let pattern_id = pattern.id.clone();
        let evidence = outcome_evidence_copy(pattern);
        let latest_reason = pattern
            .occurrences
            .first()
            .map(|occurrence| occurrence.reason.as_str())
            .filter(|reason| !reason.trim().is_empty());

        div()
            .id(SharedString::from(format!("company-lesson-{}", pattern.id)))
            .p(px(18.0))
            .border_b_1()
            .border_color(theme.border)
            .cursor_pointer()
            .hover(|style| style.bg(theme.surface_card))
            .on_click(
                cx.listener(move |this, _, _, cx| this.toggle_pattern(pattern_id.clone(), cx)),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(20.0))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .line_height(px(23.0))
                                    .text_color(theme.text)
                                    .child(SharedString::from(recurring_choice_heading(pattern))),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(format!(
                                        "Decision: {}",
                                        pattern.decision_key
                                    ))),
                            )
                            .when_some(latest_reason, |element, reason| {
                                element.child(
                                    div()
                                        .text_size(px(12.0))
                                        .line_height(px(18.0))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(format!(
                                            "Latest reason: {reason}"
                                        ))),
                                )
                            })
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from(evidence)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .pt(px(3.0))
                            .text_size(px(12.0))
                            .text_color(theme.accent)
                            .child(if expanded {
                                "Hide decisions"
                            } else {
                                "Show decisions"
                            }),
                    ),
            )
            .when(expanded, |element| {
                element.child(
                    div()
                        .mt(px(16.0))
                        .pt(px(14.0))
                        .border_t_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.text_faint)
                                .child("UNDERLYING DECISIONS"),
                        )
                        .children(
                            pattern
                                .occurrences
                                .iter()
                                .map(|occurrence| Self::render_occurrence(occurrence, theme)),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for LessonsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let patterns = self
            .lessons
            .as_ref()
            .map(|lessons| lessons.patterns.as_slice())
            .unwrap_or_default();
        let pattern_rows: Vec<AnyElement> = patterns
            .iter()
            .map(|pattern| self.render_pattern(pattern, &theme, cx))
            .collect();
        let refresh = cx.listener(|this, _, _, cx| this.load(cx));

        div()
            .id("company-os-lessons")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.surface)
            .pt(px(Theme::TITLEBAR_HEIGHT + 28.0))
            .pb(px(40.0))
            .px(px(28.0))
            .child(
                div()
                    .max_w(px(880.0))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .mb(px(26.0))
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap(px(20.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .text_size(px(30.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(theme.text)
                                            .child("Lessons"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .line_height(px(20.0))
                                            .text_color(theme.text_muted)
                                            .child("Repeated choices made by your team, with the decision context that explains them."),
                                    )
                                    .child(
                                        div()
                                            .mt(px(5.0))
                                            .text_size(px(12.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.accent)
                                            .child("Nothing changes automatically."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("company-lessons-refresh")
                                    .role(gpui::Role::Button)
                                    .aria_label("Refresh lessons")
                                    .tab_index(0)
                                    .flex_none()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(theme.border)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme.surface_card))
                                    .on_click(refresh)
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child(if self.loading {
                                        "Refreshing…"
                                    } else if self.error.is_some() || self.access_denied {
                                        "Retry"
                                    } else {
                                        "Refresh"
                                    }),
                            ),
                    )
                    .when_some(self.error.clone(), |element, error| {
                        element.child(
                            div()
                                .mb(px(16.0))
                                .p(px(12.0))
                                .rounded(px(8.0))
                                .bg(theme.danger.opacity(0.08))
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .children(if pattern_rows.is_empty() {
                                vec![div()
                                    .p(px(20.0))
                                    .border_b_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.text)
                                            .child(if self.loading {
                                                "Looking for recurring choices…"
                                            } else if self.access_denied {
                                                "Decision evidence isn't available to this account"
                                            } else if self.error.is_some() {
                                                "Decision evidence is unavailable"
                                            } else {
                                                "Nothing recurring yet"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .line_height(px(18.0))
                                            .text_color(theme.text_muted)
                                            .child(if self.loading {
                                                "Company OS is reading recorded decision episodes."
                                            } else if self.access_denied {
                                                "Ask your Company OS administrator to grant access, then retry."
                                            } else if self.error.is_some() {
                                                "Reconnect to Company OS and retry to load the recorded decisions."
                                            } else {
                                                "When the team makes the same different choice in at least two decisions, it will appear here with its recorded context."
                                            }),
                                    )
                                    .into_any_element()]
                            } else {
                                pattern_rows
                            }),
                    ),
            )
    }
}

pub(crate) fn recurring_choice_heading(pattern: &CompanyRecurringOverridePattern) -> String {
    let noun = if pattern.count == 1 { "time" } else { "times" };
    format!(
        "People chose {} over {} {} {}",
        pattern.selected_option, pattern.recommended_option, pattern.count, noun
    )
}

pub(crate) fn outcome_evidence_copy(pattern: &CompanyRecurringOverridePattern) -> String {
    if pattern.mature_outcome_episode_count == 0 {
        "Outcome evidence is still pending.".to_owned()
    } else {
        format!(
            "Mature outcome evidence is attached to {} of {} decisions.",
            pattern.mature_outcome_episode_count, pattern.count
        )
    }
}

fn format_opened_at(raw: &str) -> String {
    DateTime::parse_from_rfc3339(raw)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%-b %-d, %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(
        count: usize,
        mature_outcome_episode_count: usize,
    ) -> CompanyRecurringOverridePattern {
        CompanyRecurringOverridePattern {
            id: "pattern-1".into(),
            decision_key: "capacity-allocation".into(),
            recommended_option: "Balanced".into(),
            selected_option: "Priority".into(),
            count,
            mature_outcome_episode_count,
            occurrences: Vec::new(),
        }
    }

    #[test]
    fn explains_the_repeated_human_choice_without_a_quality_claim() {
        let pattern = pattern(3, 1);
        assert_eq!(
            recurring_choice_heading(&pattern),
            "People chose Priority over Balanced 3 times"
        );
        let evidence = outcome_evidence_copy(&pattern);
        assert_eq!(
            evidence,
            "Mature outcome evidence is attached to 1 of 3 decisions."
        );
        assert!(!evidence.to_ascii_lowercase().contains("success"));
        assert!(!evidence.to_ascii_lowercase().contains("improved"));
    }

    #[test]
    fn says_when_outcome_evidence_has_not_arrived() {
        assert_eq!(
            outcome_evidence_copy(&pattern(2, 0)),
            "Outcome evidence is still pending."
        );
    }
}
