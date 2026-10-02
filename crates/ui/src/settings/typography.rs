//! Settings → Typography: independent code/diff and terminal fonts.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px};

use crate::settings::widgets;
use crate::theme::Theme;
use crate::typography::{self, UiFontFamily};

/// One independently selectable font slot shown on this page. The interface
/// font lives on the Appearance page; these two cover fixed-prose surfaces.
#[derive(Clone, Copy)]
enum Surface {
    Code,
    Terminal,
}

impl Surface {
    const ALL: [Surface; 2] = [Surface::Code, Surface::Terminal];

    fn label(self) -> &'static str {
        match self {
            Self::Code => "Code & diff font",
            Self::Terminal => "Terminal font",
        }
    }

    fn helper(self) -> &'static str {
        match self {
            Self::Code => "Code, diffs, and file editors.",
            Self::Terminal => "Terminal output · monospace only.",
        }
    }

    fn requested(self, cx: &gpui::App) -> UiFontFamily {
        match self {
            Self::Code => typography::code_requested(cx),
            Self::Terminal => typography::terminal_requested(cx),
        }
    }

    /// The catalog this slot may pick from. Only the terminal narrows to the
    /// fixed-width subset its cell grid requires.
    fn choices(self, cx: &gpui::App) -> Vec<UiFontFamily> {
        let availability = typography::availability(cx);
        match self {
            Self::Code => availability.choices().to_vec(),
            Self::Terminal => availability.fixed_width_choices().to_vec(),
        }
    }

    fn apply(self, family: UiFontFamily, cx: &mut gpui::App) {
        match self {
            Self::Code => {
                typography::set_code_family(family, cx);
            }
            Self::Terminal => {
                typography::set_terminal_family(family, cx);
            }
        }
    }
}

pub struct TypographyPage;

impl TypographyPage {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self
    }

    fn picker(&self, surface: Surface, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let selected = surface.requested(cx);
        let choices = surface.choices(cx);
        widgets::section_card(theme).child(
            div()
                .px(px(20.0))
                .py(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(widgets::field_label(theme, surface.label()))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(surface.helper()),
                )
                .child(div().flex().flex_row().flex_wrap().gap(px(8.0)).children(
                    choices.into_iter().map(|family| {
                        let is_selected = family == selected;
                        div()
                            .id(format!("code-font-{}-{}", surface.label(), family.label()))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if is_selected {
                                theme.accent
                            } else {
                                theme.border
                            })
                            .bg(if is_selected {
                                theme.accent.opacity(0.13)
                            } else {
                                theme.input_bg
                            })
                            .font_family(family.family_name())
                            .text_size(px(12.0))
                            .text_color(if is_selected {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .cursor_pointer()
                            .hover(|el| el.bg(theme.element_hover).text_color(theme.text))
                            .on_click({
                                let family = family.clone();
                                cx.listener(move |_, _, _, cx| {
                                    surface.apply(family.clone(), cx);
                                    cx.notify();
                                })
                            })
                            .child(family.label().to_owned())
                    }),
                )),
        )
    }
}

impl Render for TypographyPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        div()
            .id("typography-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Code fonts", None))
                    .child(
                        widgets::page_subtitle(
                            &theme,
                            "Choose independently readable fonts for code, diffs, and the terminal. Changes apply immediately on this device.",
                        )
                        .max_w(px(560.0))
                        .line_height(px(20.0)),
                    )
                    .children(Surface::ALL.into_iter().map(|surface| {
                        self.picker(surface, &theme, cx)
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::Surface;

    #[test]
    fn every_surface_has_operator_copy() {
        for surface in Surface::ALL {
            assert!(!surface.label().is_empty());
            assert!(!surface.helper().is_empty());
        }
    }
}
