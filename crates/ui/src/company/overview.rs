//! The company overview and task list. All numbers and rows are server projections.

use super::*;
use company_os_viewport::TaskSessionProjection;
use gpui::Focusable;

use super::agent_groups::{BOTS_DOCK_CLEARANCE, BotsSection, bots_nav_button};
use super::queue::{
    QueueGroup, action_label, needs_attention, next_step, ordered_tasks, queue_group, unfinished,
};

fn section(theme: &Theme, title: &str, subtitle: &str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(SharedString::from(title.to_owned())),
        )
        .child(
            div()
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(subtitle.to_owned())),
        )
}

fn panel() -> gpui::Div {
    div().flex().flex_col().gap(px(12.0))
}

fn operational_metric_card(theme: &Theme, title: &str, value: String, detail: String) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(190.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(theme.border)
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(title.to_owned())),
        )
        .child(
            div()
                .text_size(px(20.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(SharedString::from(value)),
        )
        .child(
            div()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(detail)),
        )
}

fn operational_health_panel(theme: &Theme, snapshot: Option<&serde_json::Value>) -> gpui::Div {
    let Some(snapshot) = snapshot else {
        return panel().child(section(
            theme,
            "Operational health",
            "Current measurements are unavailable. Refresh to try again.",
        ));
    };
    let tool = &snapshot["tool_search"];
    let tool_value = tool["searches_per_tool_call"]
        .as_f64()
        .map(|value| format!("{value:.2} searches / tool"))
        .unwrap_or_else(|| "Unavailable".to_owned());
    let tool_detail = if tool["status"] == "measured" {
        format!(
            "{} searches · {} completed tools · Code Mode only",
            tool["searches"].as_i64().unwrap_or(0),
            tool["executed_tool_calls"].as_i64().unwrap_or(0)
        )
    } else {
        tool["reason"]
            .as_str()
            .unwrap_or("No verified tool samples")
            .to_owned()
    };
    let rate = |value: &serde_json::Value| -> (String, String) {
        match value["success_rate"].as_f64() {
            Some(rate) if value["status"] == "measured" => (
                format!("{:.1}%", rate * 100.0),
                format!(
                    "{} of {} refresh attempts succeeded",
                    value["successes"].as_i64().unwrap_or(0),
                    value["attempts"].as_i64().unwrap_or(0)
                ),
            ),
            _ => (
                if value["status"] == "insufficient_data" {
                    "No samples".to_owned()
                } else {
                    "Unavailable".to_owned()
                },
                value["reason"]
                    .as_str()
                    .unwrap_or("No verified refresh samples")
                    .to_owned(),
            ),
        }
    };
    let (connector_value, connector_detail) = rate(&snapshot["oauth"]["third_party"]);
    let (mcp_value, mcp_detail) = rate(&snapshot["oauth"]["mcp_server"]);
    let observed = snapshot["observed_at"]
        .as_str()
        .unwrap_or("time unavailable");
    let subtitle = format!("Company OS evidence · last 24 hours · observed {observed}");
    let latency = &snapshot["added_latency"];
    let (latency_value, latency_detail) = match (
        latency["status"].as_str(),
        latency["median_ms"].as_f64(),
        latency["p95_ms"].as_f64(),
        latency["p99_ms"].as_f64(),
    ) {
        (Some("measured"), Some(median), Some(p95), Some(p99)) => (
            format!("{median:.2} ms median"),
            format!(
                "P95 {p95:.2} ms · P99 {:.2} ms · {} paired Code Mode calls",
                p99,
                latency["samples"].as_i64().unwrap_or(0),
            ),
        ),
        _ => (
            if latency["status"] == "insufficient_data" {
                "No samples".to_owned()
            } else {
                "Unavailable".to_owned()
            },
            latency["reason"]
                .as_str()
                .unwrap_or("No paired tool timings are available")
                .to_owned(),
        ),
    };
    let provider_rows = snapshot["oauth"]["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["source"] == "connector")
        .take(5)
        .map(|row| {
            let provider = row["provider"].as_str().unwrap_or("Provider");
            let attempts = row["attempts"].as_i64().unwrap_or(0);
            let success = row["success_rate"].as_f64().unwrap_or(0.0) * 100.0;
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(format!(
                    "{provider}: {success:.1}% · {attempts} attempts"
                )))
        })
        .collect::<Vec<_>>();
    let recent_attempts = snapshot["oauth"]["recent_attempts"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
        .map(|row| {
            let provider = row["provider"].as_str().unwrap_or("provider");
            let outcome = row["outcome"].as_str().unwrap_or("unknown");
            let at = row["finished_at"].as_str().unwrap_or("time unavailable");
            let reason = row["reason_code"].as_str().unwrap_or("completed");
            div()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(format!(
                    "{at} · {provider} · {outcome} · {reason}"
                )))
        })
        .collect::<Vec<_>>();
    panel()
        .child(section(theme, "Operational health", &subtitle))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(10.0))
                .child(operational_metric_card(
                    theme,
                    "Tool discovery",
                    tool_value,
                    tool_detail,
                ))
                .child(operational_metric_card(
                    theme,
                    "Added latency",
                    latency_value,
                    latency_detail,
                ))
                .child(operational_metric_card(
                    theme,
                    "Connector OAuth refresh",
                    connector_value,
                    connector_detail,
                ))
                .child(operational_metric_card(
                    theme,
                    "MCP session refresh",
                    mcp_value,
                    mcp_detail,
                )),
        )
        .child(
            div()
                .mt(px(3.0))
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child("Provider refresh health"),
        )
        .when(provider_rows.is_empty(), |element| {
            element.child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .child("No provider refresh attempts have been recorded in this window."),
            )
        })
        .children(provider_rows)
        .when(!recent_attempts.is_empty(), |element| {
            element.child(
                div()
                    .mt(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child("Recent refresh evidence"),
            )
        })
        .children(recent_attempts)
}

fn relaunch_installed_desktop(cx: &mut Context<CompanyHomePage>) -> bool {
    let zeron_update::InstallKind::MacApp { bundle } = zeron_update::detect_install() else {
        return false;
    };
    zeron_update::relaunch_after_exit(std::path::Path::new("/usr/bin/open"), &bundle);
    cx.quit();
    true
}

impl CompanyHomePage {
    fn render_workspace_explorer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let query = self.path_input.read(cx).text().to_owned();
        let listing = self.workspace_listing.clone();
        let current_path = listing
            .as_ref()
            .map(|listing| listing.path.clone())
            .unwrap_or_default();
        let entries = listing
            .as_ref()
            .map(|listing| filter_workspace_entries(&listing.entries, &query))
            .unwrap_or_default();
        let breadcrumbs = workspace_breadcrumbs(&current_path)
            .into_iter()
            .enumerate()
            .map(|(index, (label, path))| {
                div()
                    .id(("workspace-breadcrumb", index))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(format!("Open {label}")))
                    .tab_index(0)
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.list_workspace(path.clone(), cx)),
                    )
                    .child(SharedString::from(label))
            });
        let rows = entries.into_iter().enumerate().map(|(index, entry)| {
            let open = entry.clone();
            let size = entry
                .size_bytes
                .map(format_bytes)
                .unwrap_or_else(|| "—".to_owned());
            div()
                .id(("workspace-entry", index))
                .role(gpui::Role::Button)
                .aria_label(SharedString::from(format!(
                    "Open {} {}",
                    if entry.is_dir() { "folder" } else { "file" },
                    entry.name
                )))
                .tab_index(0)
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|style| style.bg(theme.element_hover))
                .focus_visible(|style| style.bg(theme.element_active))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.open_workspace_entry(open.clone(), cx)),
                )
                .child(
                    crate::icons::icon(if entry.is_dir() {
                        crate::icons::FOLDER
                    } else {
                        crate::icons::DOCUMENT
                    })
                    .size(px(14.0))
                    .text_color(if entry.is_dir() {
                        theme.accent
                    } else {
                        theme.text_muted
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .child(SharedString::from(entry.name)),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(size)),
                )
        });

        let selected_path = self.file.as_ref().map(|file| file.path.clone());
        let can_preview = self.workspace_image.is_some()
            || self.file.as_ref().is_some_and(|file| {
                file.content.is_some()
                    && matches!(
                        Path::new(&file.path)
                            .extension()
                            .and_then(|extension| extension.to_str())
                            .map(str::to_ascii_lowercase)
                            .as_deref(),
                        Some("md" | "markdown")
                    )
            });
        let editor_body = if self.workspace_preview {
            if let Some(image) = self.workspace_image.clone() {
                div()
                    .id("workspace-markdown-preview")
                    .min_h(px(220.0))
                    .max_h(px(520.0))
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        img(image)
                            .max_w_full()
                            .max_h(px(496.0))
                            .object_fit(ObjectFit::Contain),
                    )
                    .into_any_element()
            } else if let Some(content) = self.file.as_ref().and_then(|file| file.content.as_ref())
            {
                let tree = parse_full(content);
                let options = RenderOptions::settled("company-workspace-preview".into());
                div()
                    .id("workspace-markdown-preview")
                    .min_h(px(220.0))
                    .max_h(px(520.0))
                    .overflow_y_scroll()
                    .p(px(14.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .child(render_tree(&tree, &options, &theme, window, &|_| None))
                    .into_any_element()
            } else {
                div().into_any_element()
            }
        } else {
            div()
                .min_h(px(220.0))
                .max_h(px(520.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .child(self.content_input.clone())
                .into_any_element()
        };

        panel()
            .child(section(
                &theme,
                "Workspace explorer",
                "Browse tenant-scoped files, preview Markdown and images, and save governed edits.",
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .children(breadcrumbs),
            )
            .child(
                div()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(8.0))
                    .p(px(8.0))
                    .child(self.path_input.clone()),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap(px(14.0))
                    .child(
                        div()
                            .id("workspace-tree-scroll")
                            .min_h(px(220.0))
                            .max_h(px(520.0))
                            .overflow_y_scroll()
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(theme.border)
                            .p(px(6.0))
                            .when_some(workspace_parent(&current_path), |element, parent| {
                                element.child(
                                    div()
                                        .id("workspace-parent")
                                        .px(px(8.0))
                                        .py(px(7.0))
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.list_workspace(parent.clone(), cx)
                                        }))
                                        .child("← Parent folder"),
                                )
                            })
                            .children(rows)
                            .when(self.workspace_loading, |element| {
                                element.child(
                                    div()
                                        .p(px(10.0))
                                        .text_size(px(12.0))
                                        .text_color(theme.text_muted)
                                        .child("Loading…"),
                                )
                            })
                            .when(
                                !self.workspace_loading
                                    && listing
                                        .as_ref()
                                        .is_some_and(|listing| listing.entries.is_empty()),
                                |element| {
                                    element.child(
                                        div()
                                            .p(px(10.0))
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child("This folder is empty."),
                                    )
                                },
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child(SharedString::from(
                                                selected_path.unwrap_or_else(|| {
                                                    "Select a file to inspect".to_owned()
                                                }),
                                            )),
                                    )
                                    .when(can_preview, |element| {
                                        element.child(
                                            div()
                                                .id("workspace-preview-toggle")
                                                .px(px(9.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .text_size(px(11.0))
                                                .cursor_pointer()
                                                .hover(|style| style.bg(theme.element_hover))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.workspace_preview =
                                                        !this.workspace_preview;
                                                    cx.notify();
                                                }))
                                                .child(if self.workspace_preview {
                                                    "Edit source"
                                                } else {
                                                    "Preview"
                                                }),
                                        )
                                    }),
                            )
                            .child(editor_body)
                            .when(
                                self.file
                                    .as_ref()
                                    .is_some_and(|file| file.content.is_some()),
                                |element| {
                                    element.child(
                                        div()
                                            .id("company-file-write")
                                            .role(gpui::Role::Button)
                                            .aria_label("Save governed workspace edit")
                                            .tab_index(0)
                                            .self_end()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(7.0))
                                            .bg(theme.accent.opacity(0.16))
                                            .text_color(theme.accent)
                                            .cursor_pointer()
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.write_file(cx)),
                                            )
                                            .child("Save governed edit"),
                                    )
                                },
                            ),
                    ),
            )
            .when(
                listing.as_ref().is_some_and(|listing| listing.truncated),
                |element| {
                    element.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.warning)
                            .child("This directory was truncated at the server limit."),
                    )
                },
            )
            .into_any_element()
    }

    fn render_work_composer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let suggestions = [
            (
                "Weekly update",
                "Prepare this week's company update using our current tasks and records.",
            ),
            (
                "Maintenance follow-up",
                "Review available maintenance requests and identify unanswered requests. Prepare a follow-up plan and message drafts with a source, owner, and next step for each request. Use only accessible records; if the required account or records are unavailable, explain what is missing and stop. Do not send messages or change external records. Separate checked facts from assumptions and leave drafts for my review.",
            ),
            (
                "Financial summary",
                "Prepare a financial summary from the available company records.",
            ),
        ];
        let empty = !self.composer.read(cx).has_draft(cx);
        div()
            .flex()
            .flex_col()
            .min_h(px(180.0))
            .gap(px(12.0))
            .child(self.composer.clone())
            .when(empty, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .children(suggestions.into_iter().enumerate().map(
                            |(index, (label, prompt))| {
                                let composer = self.composer.clone();
                                let key_composer = composer.clone();
                                let company = self
                                    .company_name
                                    .as_deref()
                                    .unwrap_or("the company")
                                    .to_owned();
                                let prompt = format!("For {company}: {prompt}");
                                let key_prompt = prompt.clone();
                                div()
                                    .id(("company-work-suggestion", index))
                                    .role(gpui::Role::Button)
                                    .aria_label(SharedString::from(format!(
                                        "Draft request: {label}"
                                    )))
                                    .tab_index(0)
                                    .px(px(12.0))
                                    .py(px(7.0))
                                    .rounded(px(16.0))
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_color(theme.text_muted)
                                    .text_size(px(12.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.element_active))
                                    .focus_visible(|style| style.bg(theme.element_active))
                                    .on_click(move |_, window, cx| {
                                        composer.update(cx, |composer, cx| {
                                            composer.suggest_company_work(prompt.clone(), cx)
                                        });
                                        window.focus(&composer.focus_handle(cx), cx);
                                    })
                                    .on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                                        if matches!(
                                            event.keystroke.key.as_str(),
                                            "enter" | "space" | " "
                                        ) {
                                            cx.stop_propagation();
                                            key_composer.update(cx, |composer, cx| {
                                                composer
                                                    .suggest_company_work(key_prompt.clone(), cx)
                                            });
                                            window.focus(&key_composer.focus_handle(cx), cx);
                                        }
                                    })
                                    .child(label)
                            },
                        )),
                )
            })
            .into_any_element()
    }

    fn render_recent_conversations(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = Theme::of(cx).clone();
        let state = self.state.read(cx);
        let recent: Vec<_> = state
            .chats
            .iter()
            .filter(|chat| {
                !chat.archived
                    && state
                        .selected_space
                        .as_ref()
                        .is_some_and(|space| chat.space_id.as_ref() == Some(space))
            })
            .take(3)
            .map(|chat| {
                (
                    chat.id.clone(),
                    chat.title
                        .clone()
                        .unwrap_or_else(|| "Untitled conversation".into()),
                    state.display_status_for(chat, Utc::now()),
                )
            })
            .collect();
        if recent.is_empty() {
            return None;
        }
        Some(
            panel()
                .child(section(
                    &theme,
                    "Conversations",
                    "Pick up where you left off.",
                ))
                .children(recent.into_iter().map(|(id, title, status)| {
                    let key_id = id.clone();
                    let label = match status {
                        zeron_proto::ChatIndicator::Working => "Working",
                        zeron_proto::ChatIndicator::AwaitingInput => "Waiting for your input",
                        zeron_proto::ChatIndicator::Completed => "Response ready",
                        zeron_proto::ChatIndicator::Errored => "Stopped with an error",
                        _ => "Open conversation",
                    };
                    div()
                        .id(SharedString::from(format!("home-conversation-{id}")))
                        .role(gpui::Role::Button)
                        .aria_label(SharedString::from(format!(
                            "Continue conversation: {title}"
                        )))
                        .tab_index(0)
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .px(px(10.0))
                        .py(px(11.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.element_hover))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(CompanyHomeEvent::OpenConversation(id.clone()))
                        }))
                        .on_key_down(cx.listener(move |_, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                cx.stop_propagation();
                                cx.emit(CompanyHomeEvent::OpenConversation(key_id.clone()));
                            }
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(14.0))
                                .child(SharedString::from(title)),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(label),
                        )
                        .child("›")
                }))
                .into_any_element(),
        )
    }

    fn task_row(&self, task: &TaskSessionProjection, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let task_id = task.task_id.clone();
        let key_task_id = task_id.clone();
        let action_task_id = task_id.clone();
        let key_action_task_id = task_id.clone();
        let latest_run_id = self.latest_run_by_task.get(&task_id).cloned();
        let owner = task.assigned_agent.as_deref().unwrap_or("Unassigned");
        let due = task
            .due_at
            .map(|due| format!(" · Due {}", due.with_timezone(&Local).format("%b %-d")))
            .unwrap_or_default();
        let state = user_facing_state(&task.state);
        div()
            .id(SharedString::from(format!("company-task-{}", task.task_id)))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!(
                "Open task: {}. {}",
                task.title,
                next_step(task)
            )))
            .tab_index(0)
            .flex()
            .items_center()
            .gap(px(12.0))
            .py(px(13.0))
            .px(px(10.0))
            .rounded(px(8.0))
            .cursor_pointer()
            .hover(|s| s.bg(theme.element_hover))
            .focus_visible(|s| s.bg(theme.element_active))
            .on_click(cx.listener(move |this, _, _, cx| this.select_task(task_id.clone(), cx)))
            .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    this.select_task(key_task_id.clone(), cx);
                }
            }))
            .child(
                div()
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .bg(if needs_attention(task) {
                        theme.warning
                    } else {
                        theme.text_faint
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .line_height(px(20.0))
                            .text_color(theme.text)
                            .child(SharedString::from(task.title.clone())),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(format!("{state} · {owner}{due}"))),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(theme.text_muted)
                            .child(next_step(task)),
                    ),
            )
            .child(
                div()
                    .text_size(px(18.0))
                    .text_color(theme.text_muted)
                    .child("›"),
            )
            .child({
                let has_run = latest_run_id.is_some();
                let label = action_label(task, has_run);
                let action_run_id = latest_run_id.clone();
                let key_run_id = latest_run_id.clone();
                div()
                    .id(SharedString::from(format!(
                        "company-task-next-action-{}",
                        task.task_id
                    )))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(label.trim_end_matches(" →")))
                    .tab_index(0)
                    .px(px(9.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .text_size(px(11.0))
                    .text_color(theme.accent)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_active))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(run_id) = action_run_id.clone() {
                            cx.emit(CompanyHomeEvent::OpenRun(run_id));
                        } else {
                            this.select_task(action_task_id.clone(), cx);
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            if let Some(run_id) = key_run_id.clone() {
                                cx.emit(CompanyHomeEvent::OpenRun(run_id));
                            } else {
                                this.select_task(key_action_task_id.clone(), cx);
                            }
                        }
                    }))
                    .child(label)
            })
            .into_any_element()
    }

    pub(super) fn render_work_detail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let goals = self
            .home
            .as_ref()
            .map(|h| h.goals.clone())
            .unwrap_or_default();
        let selected_goal = goals
            .iter()
            .find(|goal| self.work_goal.as_deref() == Some(goal.goal_id.as_str()))
            .cloned();
        let tasks = self.home.as_ref().map(ordered_tasks).unwrap_or_default();
        let visible: Vec<_> = tasks
            .iter()
            .filter(|task| {
                self.work_goal
                    .as_deref()
                    .is_none_or(|goal| task.primary_goal_id.as_deref() == Some(goal))
            })
            .filter(|task| !self.work_attention_only || needs_attention(task))
            .collect();
        let count = visible.len();
        let task_rows: Vec<_> = visible
            .into_iter()
            .map(|task| self.task_row(task, cx))
            .collect();
        let mut filters = vec![
            div()
                .id("company-work-all")
                .role(gpui::Role::Button)
                .aria_label("Show tasks for all goals")
                .tab_index(0)
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(if self.work_goal.is_none() {
                    theme.element_active
                } else {
                    theme.element_hover
                })
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.work_goal = None;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        this.work_goal = None;
                        cx.notify();
                    }
                }))
                .focus_visible(|style| style.bg(theme.element_active))
                .child("All goals")
                .into_any_element(),
        ];
        for goal in goals {
            let selected = self.work_goal.as_deref() == Some(goal.goal_id.as_str());
            let goal_id = goal.goal_id.clone();
            let key_goal_id = goal_id.clone();
            filters.push(
                div()
                    .id(SharedString::from(format!("company-goal-{}", goal.goal_id)))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(format!(
                        "Show goal context and tasks: {}",
                        goal.title
                    )))
                    .tab_index(0)
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .bg(if selected {
                        theme.element_active
                    } else {
                        theme.element_hover
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.work_goal = Some(goal_id.clone());
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.work_goal = Some(key_goal_id.clone());
                            cx.notify();
                        }
                    }))
                    .focus_visible(|style| style.bg(theme.element_active))
                    .child(SharedString::from(goal.title))
                    .into_any_element(),
            );
        }
        div()
            .id("company-work-detail")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.bg)
            .pt(px(Theme::TITLEBAR_HEIGHT + 24.0))
            .px(px(24.0))
            .pb(px(32.0))
            .child(
                div()
                    .max_w(px(1040.0))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(20.0))
                    .text_color(theme.text)
                    .child(
                        div()
                            .id("company-work-back")
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.bots_section.is_some() {
                                    this.select_bots_section(BotsSection::Bots, cx);
                                } else {
                                    this.work_details_open = false;
                                    cx.notify();
                                }
                            }))
                            .child(if self.bots_section.is_some() {
                                "← Bots"
                            } else {
                                "← Company overview"
                            }),
                    )
                    .child(section(
                        &theme,
                        "Goals & tasks",
                        "Open a task to see its brief, ownership and latest recorded progress.",
                    ))
                    .when_some(self.error.clone(), |el, error| {
                        el.child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .text_size(px(13.0))
                            .children(filters),
                    )
                    .when_some(selected_goal, |el, goal| {
                        el.child(super::ux_context::goal_context(&goal, &theme))
                    })
                    .child(
                        div()
                            .id("company-work-attention-filter")
                            .cursor_pointer()
                            .text_size(px(13.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.work_attention_only = !this.work_attention_only;
                                cx.notify();
                            }))
                            .child(if self.work_attention_only {
                                "✓ Show only work needing attention"
                            } else {
                                "□ Show only work needing attention"
                            }),
                    )
                    .child(
                        panel()
                            .child(section(
                                &theme,
                                &format!("{count} tasks"),
                                "Status and assignments are refreshed from Company OS.",
                            ))
                            .children(task_rows)
                            .when(count == 0, |el| {
                                el.child(div().py(px(18.0)).text_size(px(14.0)).child(
                                    if self.home.is_none() {
                                        "Waiting for company data…"
                                    } else {
                                        "No tasks match these filters."
                                    },
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_first_run(
        &mut self,
        evidence: first_run::FirstRunEvidence,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use recovery::RecoveryAction;

        const WORKSPACE_START: &str = "http://127.0.0.1:3050/workspace/start";
        const DOCKER_DESKTOP: &str = "https://www.docker.com/products/docker-desktop/";
        let theme = Theme::of(cx).clone();
        let control = self.render_control(cx);
        let stage = evidence.stage();
        let recovery = evidence
            .issue_code
            .as_deref()
            .map(recovery::failure_from_issue_code)
            .map(recovery::FirstRunFailure::card);
        let startup_repair = matches!(
            evidence.issue_code.as_deref(),
            Some(
                "docker_missing" | "installer_failed" | "api_unavailable" | "database_unavailable"
            )
        );
        let step_rows = ["Company", "Identity", "Model", "Proof task", "Receipt"]
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                let complete = index < stage.rank();
                let current = index == stage.rank();
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .py(px(8.0))
                    .child(
                        div()
                            .size(px(22.0))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(if complete {
                                theme.success
                            } else {
                                theme.surface_card
                            })
                            .text_color(if complete {
                                theme.on_solid
                            } else {
                                theme.text_muted
                            })
                            .text_size(px(11.0))
                            .child(if complete {
                                "✓".to_owned()
                            } else {
                                (index + 1).to_string()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(if current {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(if current || complete {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .child(label),
                    )
            });
        let recovery_actions = recovery
            .as_ref()
            .map(|card| card.actions)
            .unwrap_or(&[RecoveryAction::Retry]);
        let action_buttons = recovery_actions
            .iter()
            .copied()
            .enumerate()
            .map(|(index, action)| {
                div()
                    .id(("first-run-recovery-action", index))
                    .role(gpui::Role::Button)
                    .aria_label(action.label())
                    .tab_index(0)
                    .px(px(13.0))
                    .py(px(9.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| match action {
                        RecoveryAction::Retry if startup_repair => {
                            if !relaunch_installed_desktop(cx) {
                                this.load(cx);
                            }
                        }
                        RecoveryAction::RestartRuntime => {
                            if !relaunch_installed_desktop(cx) {
                                this.load(cx);
                            }
                        }
                        RecoveryAction::Retry
                        | RecoveryAction::RetryModelTest
                        | RecoveryAction::RetryProof
                        | RecoveryAction::RefreshReceipt
                        | RecoveryAction::ContinueWaiting => this.load(cx),
                        RecoveryAction::OpenDocker => cx.open_url(DOCKER_DESKTOP),
                        RecoveryAction::SignInAgain | RecoveryAction::RequestAccess => {
                            cx.open_url(WORKSPACE_START)
                        }
                        _ => cx.open_url(WORKSPACE_START),
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            match action {
                                RecoveryAction::Retry if startup_repair => {
                                    if !relaunch_installed_desktop(cx) {
                                        this.load(cx);
                                    }
                                }
                                RecoveryAction::RestartRuntime => {
                                    if !relaunch_installed_desktop(cx) {
                                        this.load(cx);
                                    }
                                }
                                RecoveryAction::Retry
                                | RecoveryAction::RetryModelTest
                                | RecoveryAction::RetryProof
                                | RecoveryAction::RefreshReceipt
                                | RecoveryAction::ContinueWaiting => this.load(cx),
                                RecoveryAction::OpenDocker => cx.open_url(DOCKER_DESKTOP),
                                RecoveryAction::SignInAgain | RecoveryAction::RequestAccess => {
                                    cx.open_url(WORKSPACE_START)
                                }
                                _ => cx.open_url(WORKSPACE_START),
                            }
                        }
                    }))
                    .child(action.label())
            });

        div()
            .id("company-os-first-run")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.bg)
            .text_color(theme.text)
            .pt(px(Theme::TITLEBAR_HEIGHT + 36.0))
            .px(px(32.0))
            .pb(px(40.0))
            .child(
                div()
                    .max_w(px(760.0))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(24.0))
                    .child(control)
                    .child(div().text_size(px(12.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(theme.accent).child("GUIDED FIRST RUN"))
                    .child(div().text_size(px(30.0)).line_height(px(38.0)).font_weight(gpui::FontWeight::MEDIUM).child("Choose work that matters. See what it achieves."))
                    .child(div().text_size(px(14.0)).line_height(px(21.0)).text_color(theme.text_muted).child("The guided setup opens in your browser while this desktop watches protected Company OS records. Return here at any time; progress refreshes automatically."))
                    .when_some(evidence.company_name, |element, company_name| element.child(div().text_size(px(13.0)).text_color(theme.text_muted).child(SharedString::from(format!("Active company: {company_name}")))))
                    .child(div().rounded(px(12.0)).border_1().border_color(theme.border).p(px(18.0)).flex().flex_col().children(step_rows))
                    .when_some(recovery, |element, card| element.child(
                        div().rounded(px(12.0)).bg(theme.surface_card).p(px(18.0)).flex().flex_col().gap(px(7.0))
                            .child(div().text_size(px(15.0)).font_weight(gpui::FontWeight::SEMIBOLD).child(card.title))
                            .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted).child(card.message))
                    ))
                    .child(div().flex().flex_wrap().gap(px(10.0)).children(action_buttons))
                    .child(
                        div().id("first-run-open-guided-setup").role(gpui::Role::Button).aria_label("Open guided setup").tab_index(0)
                            .px(px(16.0)).py(px(11.0)).rounded(px(8.0)).bg(theme.solid).text_color(theme.on_solid).cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| cx.open_url(WORKSPACE_START)))
                            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    cx.open_url(WORKSPACE_START);
                                }
                            }))
                            .child("Open guided setup")
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_friendly(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(first_run) = self.first_run.clone()
            && !first_run.has_authorized_company()
        {
            return self.render_first_run(first_run, cx);
        }
        let theme = Theme::of(cx).clone();
        if let Some(section) = self.bots_section {
            return self.render_bots_surface(section, cx);
        }
        if let Some(detail) = &self.task_detail {
            return detail.clone().into_any_element();
        }
        if self.work_details_open {
            return self.render_work_detail(cx);
        }
        let home = self.home.clone();
        let roster = self.roster.clone();
        let tasks = home.as_ref().map(ordered_tasks).unwrap_or_default();
        let open_count = tasks.iter().filter(|task| unfinished(task)).count();
        let attention_count = tasks.iter().filter(|task| needs_attention(task)).count();
        let team_count = roster.as_ref().map(|roster| {
            roster
                .agents
                .iter()
                .filter(|agent| agent.status == "active")
                .count()
        });
        let title = self
            .company_name
            .clone()
            .unwrap_or_else(|| "Your company".into());
        let recent = self.render_recent_conversations(cx);
        let mut queue_sections = Vec::new();
        for (group, label, empty) in [
            (
                QueueGroup::NeedsYou,
                "Needs you",
                "No blockers or overdue work in the loaded records.",
            ),
            (
                QueueGroup::Review,
                "Ready to review",
                "No pending reviews in the loaded records.",
            ),
            (QueueGroup::InProgress, "In progress", ""),
            (QueueGroup::Queued, "Queued & other work", ""),
        ] {
            let items: Vec<_> = tasks
                .iter()
                .filter(|task| queue_group(task) == group)
                .collect();
            if items.is_empty() && matches!(group, QueueGroup::InProgress | QueueGroup::Queued) {
                continue;
            }
            let count = items.len();
            let rows: Vec<_> = items
                .into_iter()
                .take(3)
                .map(|task| self.task_row(task, cx))
                .collect();
            queue_sections.push(
                panel()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(count.to_string())),
                            ),
                    )
                    .children(rows)
                    .when(count == 0, |el| {
                        el.child(
                            div()
                                .py(px(10.0))
                                .text_size(px(13.0))
                                .text_color(theme.text_muted)
                                .child(empty),
                        )
                    })
                    .when(count > 3, |el| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(format!(
                                    "Showing 3 of {count} · View all tasks for the full list."
                                ))),
                        )
                    })
                    .into_any_element(),
            );
        }
        let company_work = panel()
            .child(div().flex().flex_wrap().items_center().justify_between().gap(px(12.0))
                .child(div().text_size(px(12.0)).text_color(theme.text_muted)
                    .child(SharedString::from(if home.is_some() { format!("{open_count} open tasks · {attention_count} need action or review") } else { "Company work".to_owned() })))
                .child(div().id("home-all-tasks").role(gpui::Role::Button).aria_label("View all goals and tasks").tab_index(0)
                    .text_size(px(12.0)).text_color(theme.text_muted).cursor_pointer()
                    .hover(|style| style.text_color(theme.text)).focus_visible(|style| style.bg(theme.element_active))
                    .on_click(cx.listener(|this, _, _, cx| { this.work_goal = None; this.work_attention_only = false; this.work_details_open = true; cx.notify(); }))
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation(); this.work_goal = None; this.work_attention_only = false; this.work_details_open = true; cx.notify();
                        }
                    })).child("View all tasks →")))
            .when(home.is_some(), |el| el.child(div().flex().flex_col().gap(px(24.0)).children(queue_sections)))
            .when(home.is_none(), |el| el.child(div().py(px(12.0)).text_size(px(13.0)).text_color(theme.text_muted)
                .child(if self.loading { "Loading company work…" } else { "Company work is unavailable. Refresh to try again." })))
            .when(home.as_ref().is_some_and(|home| home.tasks.iter().any(|task| task.cache_only)), |el| el.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                .child("Based on the last loaded company records. Open a task to refresh its details.")));
        let mut goal_rows = Vec::new();
        if let Some(snapshot) = &home {
            for goal in snapshot.goals.iter().take(5) {
                let goal_id = goal.goal_id.clone();
                goal_rows.push(
                    div()
                        .id(SharedString::from(format!("home-goal-{}", goal.goal_id)))
                        .py(px(12.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.element_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.work_goal = Some(goal_id.clone());
                            this.work_attention_only = false;
                            this.work_details_open = true;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .child(SharedString::from(goal.title.clone())),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .text_size(px(12.0))
                                .text_color(theme.text_muted)
                                .child(user_facing_state(&goal.status)),
                        )
                        .into_any_element(),
                );
            }
        }
        let team_rows: Vec<_> = roster
            .as_ref()
            .map(|roster| {
                gallery_agents(roster)
                    .into_iter()
                    .take(4)
                    .map(|agent| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.0))
                            .py(px(10.0))
                            .child(avatar_element(&agent.name, 32.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(div().text_size(px(13.0)).child(SharedString::from(
                                        gallery_display_name(&agent.name),
                                    )))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .child(SharedString::from(
                                                agent.title.unwrap_or(agent.role),
                                            )),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();
        let activity = home.as_ref().map(|home| {
            Self::render_activity(
                &home.activity.iter().take(4).cloned().collect::<Vec<_>>(),
                &theme,
                cx,
            )
        });
        let overview = div()
            .flex()
            .flex_col()
            .gap(px(28.0))
            .child(operational_health_panel(
                &theme,
                self.operational_health.as_ref(),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(32.0))
                    .child(
                        panel()
                            .flex_1()
                            .min_w(px(220.0))
                            .child(section(
                                &theme,
                                "Company goals",
                                "The priorities your work supports.",
                            ))
                            .when(goal_rows.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_muted)
                                        .child(if home.is_some() {
                                            "No company goals yet."
                                        } else {
                                            "Loading goals…"
                                        }),
                                )
                            })
                            .children(goal_rows),
                    )
                    .child(
                        panel()
                            .flex_1()
                            .min_w(px(220.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .child("Your team"),
                                    )
                                    .child(
                                        div()
                                            .id("home-manage-team")
                                            .cursor_pointer()
                                            .text_size(px(12.0))
                                            .text_color(theme.text_muted)
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(CompanyHomeEvent::OpenAgents)
                                            }))
                                            .child("View agents →"),
                                    ),
                            )
                            .children(team_rows)
                            .when(roster.is_none(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(theme.text_muted)
                                        .child("Loading your team…"),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt(px(24.0))
                    .child(section(
                        &theme,
                        "Who moved work forward",
                        "Company records and results.",
                    ))
                    .when_some(activity, |el, activity| el.child(activity)),
            );
        let opportunity = self
            .pulse
            .as_ref()
            .and_then(|pulse| pulse.opportunities.first())
            .cloned()
            .map(|opportunity| {
                let accept = opportunity.clone();
                let dismiss = opportunity.clone();
                div()
                    .border_t_1()
                    .border_color(theme.border)
                    .pt(px(24.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child("Suggested next step"),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(SharedString::from(opportunity.title)),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(opportunity.summary)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(12.0))
                            .text_size(px(12.0))
                            .child(
                                div()
                                    .id("home-suggestion-accept")
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(6.0))
                                    .bg(theme.solid)
                                    .text_color(theme.on_solid)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide_pulse(accept.clone(), "accept", cx)
                                    }))
                                    .child("Create task"),
                            )
                            .child(
                                div()
                                    .id("home-suggestion-dismiss")
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .cursor_pointer()
                                    .text_color(theme.text_muted)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.decide_pulse(dismiss.clone(), "dismiss", cx)
                                    }))
                                    .child("Dismiss"),
                            ),
                    )
            });
        let workspace = self
            .workspace_open
            .then(|| self.render_workspace_explorer(window, cx));
        let tab =
            |id: &'static str, label: &'static str, selected: bool, cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .role(gpui::Role::Button)
                    .aria_label(label)
                    .tab_index(0)
                    .py(px(12.0))
                    .border_b_2()
                    .border_color(if selected {
                        theme.text
                    } else {
                        gpui::transparent_black()
                    })
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if selected {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .cursor_pointer()
                    .hover(|style| style.text_color(theme.text))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_home_tab(id, cx);
                    }))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.select_home_tab(id, cx);
                        }
                    }))
                    .child(label)
            };
        div().id("company-os-home").size_full().overflow_y_scroll().bg(theme.bg).text_color(theme.text)
            .pt(px(Theme::TITLEBAR_HEIGHT + 20.0)).px(px(32.0)).pb(px(40.0))
            .child(div().max_w(px(920.0)).mx_auto().flex().flex_col()
                .child(div().flex().items_center().gap(px(12.0))
                    .child(div().flex_1().min_w_0().text_size(px(13.0)).font_weight(gpui::FontWeight::MEDIUM).child(title))
                    .when_some(team_count, |el, count| el.child(div().id("home-team-count").text_size(px(12.0)).text_color(theme.text_muted).cursor_pointer()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenAgents))).child(SharedString::from(format!("{count} active agents")))))
                    .child(div().id("company-refresh").role(gpui::Role::Button).aria_label("Refresh company").tab_index(0)
                        .size(px(28.0)).rounded(px(6.0)).flex().items_center().justify_center().cursor_pointer().text_color(theme.text_muted)
                        .hover(|style| style.bg(theme.element_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.invoke_control_action("cockpit.refresh", cx)))
                        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); this.invoke_control_action("cockpit.refresh", cx); }
                        })).child(if self.loading { "…" } else { "↻" })))
                .child(self.render_control(cx))
                .when_some(self.error.clone(), |el, error| el.child(div().mt(px(20.0)).text_size(px(13.0)).text_color(theme.danger).child(error)))
                .child(div().pt(px(28.0)).pb(px(20.0)).flex().flex_col().gap(px(8.0))
                    .child(div().text_size(px(28.0)).line_height(px(36.0)).font_weight(gpui::FontWeight::MEDIUM).child("What needs you today?"))
                    .child(div().text_size(px(14.0)).text_color(theme.text_muted).child("Review decisions, follow progress, and keep work moving.")))
                .child(div().mt(px(16.0)).flex().gap(px(24.0)).border_b_1().border_color(theme.border)
                    .child(tab("home-recent-tab", "Today", !self.overview_open && !self.beads_open && !self.traces_open, cx))
                    .child(tab("home-bots-tab", "Bots", false, cx))
                    .child(tab("home-overview-tab", "Company overview", self.overview_open, cx))
                    .child(tab("home-agent-chat-tab", "Company AgentChat", false, cx))
                    .child(div().id("home-model-chat").role(gpui::Role::Button).aria_label("Open chat and choose an OMP, Codex, or Claude model").tab_index(0)
                        .py(px(12.0)).text_size(px(13.0)).font_weight(gpui::FontWeight::MEDIUM).text_color(theme.accent).cursor_pointer()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenModelChat)))
                        .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); cx.emit(CompanyHomeEvent::OpenModelChat); }
                        })).child("Model chat ↗"))
                    .child(tab("home-beads-tab", "Beads", self.beads_open, cx))
                    .child(tab("home-traces-tab", "Traces", self.traces_open, cx)))
                .child(div().pt(px(24.0)).flex().flex_col().gap(px(28.0))
                    .child(if self.traces_open {
                        div().when_some(self.traces_panel.clone(), |el, panel| el.child(panel)).into_any_element()
                    } else if self.beads_open {
                        div().when_some(self.beads_panel.clone(), |el, panel| el.child(panel)).into_any_element()
                    } else if self.overview_open { overview.into_any_element() } else {
                        div().flex().flex_col().gap(px(28.0)).child(company_work)
                            .child(div().border_t_1().border_color(theme.border).pt(px(24.0)).flex().flex_col().gap(px(14.0))
                                .child(section(&theme, "Start new work", "Describe the result you need, or prepare a maintenance follow-up for review."))
                                .child(div().id("home-connect-account").role(gpui::Role::Button).aria_label("Open accounts and connectors").tab_index(0)
                                    .text_size(px(12.0)).text_color(theme.text_muted).cursor_pointer().focus_visible(|s| s.bg(theme.element_active))
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenConnectors)))
                                    .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") { cx.stop_propagation(); cx.emit(CompanyHomeEvent::OpenConnectors); }
                                    })).child("Need source records? Check your connected accounts →"))
                                .child(self.render_work_composer(cx)))
                            .when_some(recent, |el, recent| el.child(recent)).into_any_element()
                    })
                    .when(!self.beads_open && !self.traces_open, |el| el.when_some(opportunity, |el, opportunity| el.child(opportunity))))
                .when_some(self.status.clone(), |el, status| el.child(div().mt(px(16.0)).text_size(px(13.0)).child(status)))
                .when(self.overview_open && !self.traces_open, |el| el.child(div().mt(px(28.0)).border_t_1().border_color(theme.border).pt(px(20.0))
                    .flex().flex_col().gap(px(20.0))
                    .child(div().flex().flex_wrap().gap(px(20.0)).text_size(px(12.0)).text_color(theme.text_muted)
                        .child(div().id("home-system-details").cursor_pointer().on_click(cx.listener(|this, _, _, cx| { this.memory_details_open = !this.memory_details_open; cx.notify(); }))
                            .child(if self.memory_details_open { "Hide diagnostics ↑" } else { "Diagnostics ↓" }))
                        .child(div().id("home-workspace-details").cursor_pointer().on_click(cx.listener(|this, _, _, cx| this.toggle_workspace(cx)))
                            .child(if self.workspace_open { "Hide workspace files ↑" } else { "Workspace files ↓" })))
                    .when(self.memory_details_open, |el| el.child(self.render_memory(self.memory.as_ref(), &theme)))
                    .when_some(workspace, |el, workspace| el.child(workspace)))))
            .into_any_element()
    }

    pub(crate) fn bots_section(&self) -> Option<BotsSection> {
        self.bots_section
    }

    /// Bots keeps the shell's sidebar and titlebar; its bottom bar switches
    /// the page underneath in place.
    fn render_bots_surface(&mut self, section: BotsSection, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        // A group room has its own composer at the bottom; the bar would
        // cover it, and the room's back button returns to the roster.
        let in_room = matches!(section, BotsSection::Bots | BotsSection::Sessions)
            && self
                .bots_panel
                .as_ref()
                .is_some_and(|panel| panel.read(cx).showing_group());
        let content: AnyElement = match section {
            BotsSection::Bots | BotsSection::Sessions => div()
                .size_full()
                .min_h_0()
                .pt(px(Theme::TITLEBAR_HEIGHT))
                .flex()
                .flex_col()
                .when_some(self.bots_panel.clone(), |el, panel| el.child(panel))
                .into_any_element(),
            BotsSection::AgentChat => div()
                .size_full()
                .min_h_0()
                .pt(px(Theme::TITLEBAR_HEIGHT))
                .pb(px(BOTS_DOCK_CLEARANCE))
                .flex()
                .flex_col()
                .when_some(self.agent_chat_panel.clone(), |el, panel| el.child(panel))
                .into_any_element(),
            BotsSection::Tasks => {
                let page = match &self.task_detail {
                    Some(detail) => detail.clone().into_any_element(),
                    None => self.render_work_detail(cx),
                };
                div()
                    .size_full()
                    .min_h_0()
                    .pb(px(BOTS_DOCK_CLEARANCE))
                    .flex()
                    .flex_col()
                    .child(page)
                    .into_any_element()
            }
        };
        div()
            .id("company-os-bots-surface")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.bg)
            .text_color(theme.text)
            .child(content)
            .when(!in_room, |el| {
                el.child(self.render_bots_dock(section, &theme, cx))
            })
            .into_any_element()
    }

    fn render_bots_dock(
        &self,
        active: BotsSection,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = |id: &'static str,
                    label: &'static str,
                    icon: &'static str,
                    section: BotsSection,
                    cx: &mut Context<Self>| {
            bots_nav_button(id, label, icon, active == section, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.select_bots_section(section, cx)))
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        this.select_bots_section(section, cx);
                    }
                }))
        };
        let sections = div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .p(px(5.0))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface_card.opacity(0.88))
            .child(item(
                "bots-home-nav-bots",
                "Bots",
                crate::icons::BOT,
                BotsSection::Bots,
                cx,
            ))
            .child(item(
                "bots-home-nav-agentchat",
                "AgentChat",
                crate::icons::CHAT_ROUND_LINE,
                BotsSection::AgentChat,
                cx,
            ))
            .child(item(
                "bots-home-nav-sessions",
                "Sessions",
                crate::icons::CLOCK_CIRCLE,
                BotsSection::Sessions,
                cx,
            ))
            .child(item(
                "bots-home-nav-tasks",
                "Tasks",
                crate::icons::LIST,
                BotsSection::Tasks,
                cx,
            ));
        let compose = bots_nav_button(
            "bots-home-nav-compose",
            "Start a new session",
            crate::icons::PEN_NEW_SQUARE,
            false,
            theme,
        )
        .size(px(58.0))
        .bg(theme.surface_card.opacity(0.88))
        .border_1()
        .border_color(theme.border)
        .on_click(cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenModelChat)));
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .pb(px(12.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(sections)
                    .child(compose),
            )
            .into_any_element()
    }
}
