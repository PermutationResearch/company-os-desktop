//! Settings → Typography: independent source, terminal, and diff fonts.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px};

use crate::settings::widgets;
use crate::theme::Theme;
use crate::typography::{self, CodeFontFamily, CodeSurface};

pub struct TypographyPage;

impl TypographyPage {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self
    }

    fn picker(&self, surface: CodeSurface, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let selected = surface.get(typography::preferences(cx));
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
                    CodeFontFamily::ALL.into_iter().map(|family| {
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
                            .font_family(family.family())
                            .text_size(px(12.0))
                            .text_color(if is_selected {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .cursor_pointer()
                            .hover(|el| el.bg(theme.element_hover).text_color(theme.text))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                typography::set(surface, family, cx);
                                cx.notify();
                            }))
                            .child(family.label())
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
                            "Choose independently readable fonts for source, terminal, and diffs. Changes apply immediately on this device.",
                        )
                        .max_w(px(560.0))
                        .line_height(px(20.0)),
                    )
                    .children(CodeSurface::ALL.into_iter().map(|surface| {
                        self.picker(surface, &theme, cx)
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use crate::typography::CodeSurface;

    #[test]
    fn every_code_surface_has_operator_copy() {
        for surface in CodeSurface::ALL {
            assert!(!surface.label().is_empty());
            assert!(!surface.helper().is_empty());
        }
    }
}
