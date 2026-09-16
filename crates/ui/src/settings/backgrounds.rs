//! A visual picker for device-local chat backgrounds.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, Image, IntoElement, ObjectFit, PathPromptOptions, Render, SharedString,
    StyledImage as _, Task, Window, div, img, prelude::*, px,
};

use crate::{background, popover, settings::widgets, theme::Theme};

const OPACITY_TRACK_WIDTH: f32 = 280.0;
const OPACITY_TRACK_HEIGHT: f32 = 24.0;
const OPACITY_THUMB_SIZE: f32 = 16.0;

/// Marker for the background-opacity drag gesture. The drag ghost is invisible;
/// the track itself remains in place while the pointer is moved.
struct OpacityDrag;

struct OpacityDragGhost;

impl Render for OpacityDragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

pub struct BackgroundPicker {
    busy: bool,
    error: Option<String>,
    upload_task: Option<Task<()>>,
}

impl BackgroundPicker {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            busy: false,
            error: None,
            upload_task: None,
        }
    }

    fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.error = background::select(id, cx).err();
        cx.notify();
    }

    fn drag_opacity(
        &mut self,
        event: &gpui::DragMoveEvent<OpacityDrag>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let width = f32::from(event.bounds.size.width).max(OPACITY_THUMB_SIZE);
        let left = f32::from(event.bounds.left());
        let x = f32::from(event.event.position.x) - left;
        let start = OPACITY_THUMB_SIZE / 2.0;
        let end = (width - OPACITY_THUMB_SIZE / 2.0).max(start + 1.0);
        let value = ((x - start) / (end - start)).clamp(0.0, 1.0);
        if let Err(error) = background::set_opacity(value, cx) {
            self.error = Some(error);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn nudge_opacity(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = background::artwork_opacity(Theme::of(cx), cx);
        let next = match event.keystroke.key.as_str() {
            "left" | "down" => Some(current - 0.05),
            "right" | "up" => Some(current + 0.05),
            "home" => Some(0.0),
            "end" => Some(1.0),
            _ => None,
        };
        let Some(next) = next else {
            return;
        };
        cx.stop_propagation();
        if let Err(error) = background::set_opacity(next, cx) {
            self.error = Some(error);
        }
        cx.notify();
    }

    fn reset_opacity(&mut self, cx: &mut Context<Self>) {
        self.error = background::reset_opacity(cx).err();
        cx.notify();
    }

    fn opacity_slider(&self, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let value = background::artwork_opacity(theme, cx);
        let thumb_left =
            OPACITY_THUMB_SIZE / 2.0 + value * (OPACITY_TRACK_WIDTH - OPACITY_THUMB_SIZE);
        div()
            .id("chat-background-opacity-slider")
            .role(gpui::Role::Slider)
            .aria_label("Background opacity")
            .aria_value(format!("{:.0}%", value * 100.0))
            .aria_numeric_value(f64::from(value))
            .aria_numeric_value_step(0.05)
            .aria_min_numeric_value(0.0)
            .aria_max_numeric_value(1.0)
            .tab_index(0)
            .w(px(OPACITY_TRACK_WIDTH))
            .h(px(OPACITY_TRACK_HEIGHT))
            .relative()
            .cursor_pointer()
            .on_key_down(cx.listener(Self::nudge_opacity))
            .on_drag(OpacityDrag, |_, _, _, cx| cx.new(|_| OpacityDragGhost))
            .on_drag_move::<OpacityDrag>(cx.listener(Self::drag_opacity))
            .child(
                div()
                    .absolute()
                    .left(px(OPACITY_THUMB_SIZE / 2.0))
                    .right(px(OPACITY_THUMB_SIZE / 2.0))
                    .top(px((OPACITY_TRACK_HEIGHT - 6.0) / 2.0))
                    .h(px(6.0))
                    .rounded(px(3.0))
                    .bg(theme.border)
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(value))
                            .rounded(px(3.0))
                            .bg(theme.accent),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(thumb_left - OPACITY_THUMB_SIZE / 2.0))
                    .top(px((OPACITY_TRACK_HEIGHT - OPACITY_THUMB_SIZE) / 2.0))
                    .w(px(OPACITY_THUMB_SIZE))
                    .h(px(OPACITY_THUMB_SIZE))
                    .rounded(px(OPACITY_THUMB_SIZE / 2.0))
                    .bg(theme.surface)
                    .border_2()
                    .border_color(theme.accent),
            )
            .into_any_element()
    }

    fn opacity_control(
        &self,
        theme: &Theme,
        settings: &background::preferences::BackgroundSettings,
        cx: &Context<Self>,
    ) -> AnyElement {
        let automatic = settings.opacity.is_none();
        let value = background::artwork_opacity(theme, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(widgets::field_label(theme, "Background opacity"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(format!("{:.0}%", value * 100.0))
                            .when(!automatic, |row| {
                                row.child(
                                    popover::btn_ghost(
                                        theme,
                                        "Automatic",
                                        "reset-background-opacity",
                                    )
                                    .id("reset-chat-background-opacity")
                                    .role(gpui::Role::Button)
                                    .aria_label("Use automatic background opacity")
                                    .tab_index(0)
                                    .focus_visible(|style| style.border_color(theme.accent))
                                    .on_click(cx.listener(|this, _, _, cx| this.reset_opacity(cx)))
                                    .on_key_down(cx.listener(
                                        |this, event: &gpui::KeyDownEvent, _, cx| {
                                            if matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space" | " "
                                            ) {
                                                cx.stop_propagation();
                                                this.reset_opacity(cx);
                                            }
                                        },
                                    )),
                                )
                            }),
                    ),
            )
            .child(self.opacity_slider(theme, cx))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child(if automatic {
                        "Automatic for the current theme until you adjust it."
                    } else {
                        "Drag to make the picture softer or more visible."
                    }),
            )
            .into_any_element()
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(dir) = background::data_dir(cx) else {
            self.error = Some("Background settings are not ready yet.".into());
            cx.notify();
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use image".into()),
        });
        self.busy = true;
        self.error = None;
        cx.notify();
        self.upload_task = Some(cx.spawn(async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(mut paths))) => match paths.pop() {
                    Some(path) => {
                        cx.background_executor()
                            .spawn(async move {
                                let custom = background::storage::import_image(&path, &dir)?;
                                let loaded = background::storage::load_custom(&custom, &dir)?;
                                Ok(Some((custom, loaded)))
                            })
                            .await
                    }
                    None => Ok(None),
                },
                Ok(Ok(None)) => Ok(None),
                _ => Err("Could not open the image picker. Try again.".to_string()),
            };
            this.update(cx, |this, cx| {
                this.busy = false;
                this.error = match result {
                    Ok(Some((custom, loaded))) => background::use_upload(custom, loaded, cx).err(),
                    Ok(None) => None,
                    Err(error) => Some(error),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn tile(
        &self,
        id: &str,
        label: &str,
        artwork: Option<Arc<Image>>,
        selected: bool,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let click_id = id.to_string();
        let key_id = id.to_string();
        let accessibility = format!(
            "Chat background: {label}{}",
            if selected { ", selected" } else { "" }
        );
        div()
            .id(SharedString::from(format!("background-{id}")))
            .role(gpui::Role::Button)
            .aria_label(accessibility)
            .tab_index(0)
            .w(px(156.0))
            .flex_none()
            .p(px(3.0))
            .border_2()
            .border_color(if selected {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .rounded(px(10.0))
            .cursor_pointer()
            .hover(|style| style.bg(theme.element_hover))
            .focus_visible(|style| style.border_color(theme.accent))
            .on_click(cx.listener(move |this, _, _, cx| this.select(&click_id, cx)))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.select(&key_id, cx);
                }
            }))
            .child(
                div()
                    .w_full()
                    .h(px(84.0))
                    .overflow_hidden()
                    .rounded(px(6.0))
                    .bg(theme.bg)
                    .when_some(artwork, |tile, image| {
                        tile.child(
                            img(image)
                                .id(SharedString::from(format!(
                                    "chat-background-tile-artwork-{id}"
                                )))
                                .size_full()
                                .object_fit(ObjectFit::Cover)
                                .rounded(px(6.0)),
                        )
                    })
                    .when(id == "plain", |tile| {
                        tile.flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child("Aa")
                    }),
            )
            .child(
                div()
                    .px(px(4.0))
                    .pt(px(8.0))
                    .pb(px(3.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .text_color(theme.text)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(label.to_string())),
                    )
                    .when(selected, |row| {
                        row.child(div().text_color(theme.accent).child("✓"))
                    }),
            )
            .into_any_element()
    }

    fn section(
        title: &'static str,
        description: &'static str,
        tiles: Vec<AnyElement>,
        theme: &Theme,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(description),
                    ),
            )
            .child(div().flex().flex_wrap().gap(px(10.0)).children(tiles))
            .into_any_element()
    }
}

impl Render for BackgroundPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let settings = background::settings(cx);
        let selected = &settings.selected;
        let selected_name = if settings.adaptive {
            let scene = if selected == "plain" {
                "Plain"
            } else if selected == "custom" {
                "Your image"
            } else {
                background::catalog::find_preset(selected)
                    .map(|preset| preset.label)
                    .unwrap_or("Original")
            };
            format!("Adaptive · {scene}")
        } else if selected == "plain" {
            "Plain".to_string()
        } else if selected == "custom" {
            "Your image".to_string()
        } else {
            background::catalog::find_preset(selected)
                .map(|preset| preset.label)
                .unwrap_or("Original")
                .to_string()
        };
        let mut basics = vec![
            self.tile(
                "plain",
                "Plain",
                None,
                !settings.adaptive && selected == "plain",
                &theme,
                cx,
            ),
            self.tile(
                "adaptive",
                "Adaptive",
                background::current_image(cx),
                settings.adaptive,
                &theme,
                cx,
            ),
        ];
        let mut animated_tiles = Vec::new();
        let mut dark_tiles = Vec::new();
        let mut light_tiles = Vec::new();
        for preset in background::catalog::PRESETS {
            let tile = self.tile(
                preset.id,
                preset.label,
                background::preset_image(preset.id),
                !settings.adaptive && selected == preset.id,
                &theme,
                cx,
            );
            if preset.is_animated() {
                animated_tiles.push(tile);
                continue;
            }
            match preset.mode {
                background::catalog::BackgroundMode::Dark => dark_tiles.push(tile),
                background::catalog::BackgroundMode::Light => light_tiles.push(tile),
            }
        }
        if settings.custom.is_some() {
            basics.push(self.tile(
                "custom",
                "Your image",
                background::custom_image(cx),
                !settings.adaptive && selected == "custom",
                &theme,
                cx,
            ));
        }
        let error = self.error.clone().or_else(|| background::load_error(cx));
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(widgets::field_label(&theme, "Chat background"))
                    .child(
                        popover::btn_primary(
                            &theme,
                            if self.busy {
                                "Adding image…"
                            } else {
                                "Upload image"
                            },
                        )
                        .id("upload-chat-background")
                        .role(gpui::Role::Button)
                        .aria_label(if self.busy {
                            "Adding background image"
                        } else {
                            "Upload background image"
                        })
                        .tab_index(0)
                        .focus_visible(|style| style.border_color(theme.accent))
                        .on_click(cx.listener(|this, _, _, cx| this.upload(cx)))
                        .on_key_down(cx.listener(
                            |this, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.upload(cx);
                                }
                            },
                        )),
                    ),
            )
            .child(widgets::page_subtitle(
                &theme,
                "Choose a picture for all your chats. Saved on this device.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .w_full()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(format!("Preview · {selected_name}")),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .rounded(px(10.0))
                            .overflow_hidden()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.bg)
                            .child(
                                // Wallpaper subjects often sit at the lower edge.
                                // Show the full composition; keep UI copy outside it.
                                div()
                                    .relative()
                                    .w_full()
                                    .aspect_ratio(16.0 / 9.0)
                                    .flex_none()
                                    .overflow_hidden()
                                    .when_some(background::current_image(cx), |preview, image| {
                                        preview
                                            .child(
                                                img(image)
                                                    .id("chat-background-preview-artwork")
                                                    .absolute()
                                                    .inset_0()
                                                    .size_full()
                                                    .object_fit(ObjectFit::Contain)
                                                    .rounded_tl(px(10.0))
                                                    .rounded_tr(px(10.0)),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .rounded_tl(px(10.0))
                                                    .rounded_tr(px(10.0))
                                                    .bg(theme.bg.opacity(
                                                        background::overlay_opacity(&theme, cx),
                                                    )),
                                            )
                                    }),
                            )
                            .child(
                                div()
                                    .p(px(10.0))
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .child(
                                    div()
                                        .rounded(px(8.0))
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.surface)
                                        .px(px(12.0))
                                        .py(px(8.0))
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .truncate()
                                        .child(
                                            "Describe a task, ask a question, or share an idea…",
                                        ),
                                ),
                            ),
                    ),
            )
            .child(self.opacity_control(&theme, &settings, cx))
            .child(Self::section(
                "Basics",
                "Use a plain canvas, adaptive artwork, or your uploaded image.",
                basics,
                &theme,
            ))
            .child(Self::section(
                "Animated",
                "Looping artwork for dark themes. Choose Plain for a still canvas.",
                animated_tiles,
                &theme,
            ))
            .child(Self::section(
                "Dark mode",
                "Dark artwork designed for a dark Company OS theme.",
                dark_tiles,
                &theme,
            ))
            .child(Self::section(
                "Light mode",
                "White and light artwork designed for a light Company OS theme.",
                light_tiles,
                &theme,
            ))
            .child(widgets::page_subtitle(
                &theme,
                "PNG, JPG, WebP or GIF · up to 20 MB. Your original file stays where it is.",
            ))
            .when_some(error, |picker, error| {
                picker.child(widgets::error_strip(&theme, error))
            })
    }
}
