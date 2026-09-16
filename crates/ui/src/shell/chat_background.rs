//! The operator-supplied artwork belongs to the chat canvas only.
//! Embedded bytes keep the background available after packaging and offline.

use gpui::{App, Div, ObjectFit, StyledImage as _, div, img, prelude::*};

use crate::theme::Theme;

/// A fixed, decorative layer behind both the new-chat canvas and transcript.
/// No focus, mouse, or scroll handlers: the chat's controls keep owning input.
pub(super) fn render(theme: &Theme, cx: &App) -> Div {
    let shade = crate::background::overlay_opacity(theme, cx);
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(theme.bg)
        .when_some(crate::background::current_image(cx), |canvas, artwork| {
            canvas
                // GPUI retains animated-image frame state and requests the
                // next paint only for elements with a stable global ID.
                .child(
                    img(artwork)
                        .id("chat-background-artwork")
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .child(div().absolute().inset_0().bg(theme.bg.opacity(shade)))
        })
}
