//! Shared presentation for Home and agent-design chat. Callers own submission,
//! tools and permissions; these helpers only render the composer frame.

use crate::theme::Theme;
use gpui::{Div, div, prelude::*, px};

pub(crate) fn surface(theme: &Theme) -> Div {
    div()
        .rounded(px(16.0))
        .bg(theme.surface_card)
        .border_1()
        .border_color(theme.border)
}

pub(crate) fn input_region() -> Div {
    div()
        .flex_1()
        .min_h_0()
        .px(px(20.0))
        .pt(px(20.0))
        .pb(px(12.0))
}

pub(crate) fn actions_row() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.0))
        .px(px(12.0))
        .pb(px(12.0))
}

pub(crate) fn send_circle(theme: &Theme) -> Div {
    div()
        .size(px(28.0))
        .flex_none()
        .rounded_full()
        .bg(theme.text)
        .flex()
        .items_center()
        .justify_center()
}
