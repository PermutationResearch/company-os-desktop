//! Goal and contribution context from Company OS projections, never local claims.

use company_os_viewport::{ActivityProjection, GoalProjection};
use gpui::{SharedString, div, prelude::*, px};

use crate::theme::Theme;

pub(super) fn goal_context(goal: &GoalProjection, theme: &Theme) -> gpui::AnyElement {
    let description = goal
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    div()
        .id("selected-goal-context")
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::SEMIBOLD)
            .child(SharedString::from(goal.title.clone())))
        .child(div().text_size(px(12.0)).text_color(theme.text_muted)
            .child("Purpose and success context · saved in Company OS"))
        .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text)
            .child(SharedString::from(description.unwrap_or("No purpose or success context has been saved for this goal yet.").to_owned())))
        .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
            .child("Review each result against this goal's context. Task completion alone does not establish that the goal was achieved."))
        .when(goal.cache_only, |el| el.child(div().text_size(px(11.0)).text_color(theme.text_faint)
            .child("Read-only goal projection. Goal changes belong in Company OS.")))
        .into_any_element()
}

pub(super) fn contribution_context(row: &ActivityProjection) -> Option<String> {
    let actor = row.actor.as_deref()?.trim();
    if actor.is_empty() {
        return None;
    }
    let action = row
        .action
        .as_deref()
        .unwrap_or("activity")
        .replace('_', " ");
    let provenance = match row.origin.as_deref() {
        Some("system") => "Company OS record",
        Some("external") => "Caller-posted record",
        _ => "Provenance unavailable",
    };
    Some(format!("Recorded by {actor} · {action} · {provenance}"))
}
