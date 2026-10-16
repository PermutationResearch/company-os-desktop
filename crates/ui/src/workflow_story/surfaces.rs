//! Read-only GPUI rendering of the closed Company Surface v0 vocabulary.
//! Approval and action controls remain in the host-owned workflow view.

use company_os_viewport::sanitize_public_text;
use gpui::{AnyElement, Context, Hsla, SharedString, div, prelude::*, px};
use serde_json::Value;

fn text(value: &Value, field: &str) -> SharedString {
    sanitize_public_text(value.get(field).and_then(Value::as_str).unwrap_or("")).into()
}

fn children(
    value: &Value,
    depth: usize,
    remaining: &mut usize,
    surface: Hsla,
    wash: Hsla,
    ink: Hsla,
    muted: Hsla,
    border: Hsla,
    surface_id: &str,
    cx: &mut Context<super::WorkflowStoryPage>,
) -> Vec<AnyElement> {
    value
        .get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(128)
        .map(|child| {
            render_node(
                child,
                depth + 1,
                remaining,
                surface,
                wash,
                ink,
                muted,
                border,
                surface_id,
                cx,
            )
        })
        .collect()
}

fn render_node(
    value: &Value,
    depth: usize,
    remaining: &mut usize,
    surface: Hsla,
    wash: Hsla,
    ink: Hsla,
    muted: Hsla,
    border: Hsla,
    surface_id: &str,
    cx: &mut Context<super::WorkflowStoryPage>,
) -> AnyElement {
    if depth > 8 || *remaining == 0 {
        return div()
            .text_size(px(11.0))
            .text_color(muted)
            .child("Surface content exceeds display bounds")
            .into_any_element();
    }
    *remaining -= 1;
    match value.get("type").and_then(Value::as_str).unwrap_or("") {
        "stack" => div()
            .flex()
            .flex_col()
            .gap(px(9.0))
            .children(children(
                value, depth, remaining, surface, wash, ink, muted, border, surface_id, cx,
            ))
            .into_any_element(),
        "row" => div()
            .flex()
            .flex_wrap()
            .gap(px(9.0))
            .children(children(
                value, depth, remaining, surface, wash, ink, muted, border, surface_id, cx,
            ))
            .into_any_element(),
        "section" => div()
            .mt(px(9.0))
            .pt(px(9.0))
            .border_t_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(ink)
                    .child(text(value, "title")),
            )
            .children(children(
                value, depth, remaining, surface, wash, ink, muted, border, surface_id, cx,
            ))
            .into_any_element(),
        "text" => div()
            .text_size(px(12.0))
            .line_height(px(18.0))
            .text_color(ink)
            .child(text(value, "text"))
            .into_any_element(),
        "markdown" => div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(muted)
                    .child("Markdown · plain text preview"),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(ink)
                    .child(text(value, "text")),
            )
            .into_any_element(),
        "badge" => div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(border)
            .text_size(px(11.0))
            .text_color(ink)
            .child(text(value, "label"))
            .into_any_element(),
        "kv" => div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .children(
                value
                    .get("entries")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(100)
                    .map(|entry| {
                        div()
                            .flex()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .min_w(px(110.0))
                                    .text_size(px(11.0))
                                    .text_color(muted)
                                    .child(text(entry, "label")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ink)
                                    .child(text(entry, "value")),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element(),
        "table" => {
            let columns = value.get("columns").and_then(Value::as_array);
            let rows = value.get("rows").and_then(Value::as_array);
            div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(border)
                .rounded(px(6.0))
                .children(
                    columns
                        .into_iter()
                        .flatten()
                        .take(12)
                        .map(|column| {
                            div()
                                .px(px(8.0))
                                .py(px(5.0))
                                .text_size(px(10.0))
                                .text_color(muted)
                                .child(sanitize_public_text(column.as_str().unwrap_or("")))
                                .into_any_element()
                        })
                        .collect::<Vec<_>>(),
                )
                .children(
                    rows.into_iter()
                        .flatten()
                        .take(100)
                        .map(|row| {
                            div()
                                .flex()
                                .flex_wrap()
                                .border_t_1()
                                .border_color(border)
                                .children(
                                    row.as_array()
                                        .into_iter()
                                        .flatten()
                                        .take(12)
                                        .map(|cell| {
                                            div()
                                                .min_w(px(90.0))
                                                .px(px(8.0))
                                                .py(px(6.0))
                                                .text_size(px(11.0))
                                                .text_color(ink)
                                                .child(sanitize_public_text(
                                                    cell.as_str().unwrap_or(""),
                                                ))
                                                .into_any_element()
                                        })
                                        .collect::<Vec<_>>(),
                                )
                                .into_any_element()
                        })
                        .collect::<Vec<_>>(),
                )
                .into_any_element()
        }
        "code" | "diff" => div()
            .p(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(border)
            .text_size(px(11.0))
            .text_color(ink)
            .child(text(value, "text"))
            .into_any_element(),
        "input" => div()
            .p(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(border)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(ink)
                    .child(text(value, "label")),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(muted)
                    .child("Respond through Company OS AgentChat."),
            )
            .into_any_element(),
        "artifactRef" | "resourceRef" | "actionRef" => {
            let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
            let id_field = match kind {
                "artifactRef" => "artifactId",
                "resourceRef" => "resourceId",
                _ => "actionId",
            };
            div()
                .p(px(9.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(border)
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(ink)
                        .child(text(value, "label")),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(muted)
                        .child(text(value, id_field)),
                )
                .when(kind == "actionRef", |el| {
                    el.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(muted)
                            .child("Inspect the trusted workflow approval controls before acting."),
                    )
                })
                .into_any_element()
        }
        "workspaceRequest" => {
            let node_key = value
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let operation = value.get("operation").and_then(Value::as_str).unwrap_or("");
            let resource_kind = value
                .get("resourceKind")
                .and_then(Value::as_str)
                .unwrap_or("");
            let resource_id = value
                .get("resourceId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let action_label = match (operation, resource_kind) {
                ("open", "task") => "Open linked task",
                ("open", "run") => "Open linked run",
                ("split", "task") => "Split linked task beside this run",
                _ => "Review linked workspace request",
            };
            let target = SharedString::from(format!("{resource_kind}:{resource_id}"));
            let surface_id = surface_id.to_owned();
            let key_for_action = node_key.clone();
            div()
                .id(SharedString::from(format!(
                    "surface-workspace-request-{node_key}"
                )))
                .p(px(10.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(border)
                .role(gpui::Role::Button)
                .aria_label(action_label)
                .bg(wash)
                .cursor_pointer()
                .hover(|style| style.bg(surface))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.activate_surface_workspace_request(
                        surface_id.clone(),
                        key_for_action.clone(),
                        uuid::Uuid::new_v4().to_string(),
                        cx,
                    );
                }))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(action_label),
                )
                .child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(11.0))
                        .text_color(muted)
                        .child(text(value, "label")),
                )
                .child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(10.0))
                        .text_color(muted)
                        .child(target),
                )
                .into_any_element()
        }
        _ => div()
            .text_size(px(11.0))
            .text_color(muted)
            .child("Unsupported Surface element")
            .into_any_element(),
    }
}

pub(super) fn render_surfaces(
    items: &[Value],
    interactive: &std::collections::HashMap<String, gpui::Entity<crate::openui_host::OpenUIHost>>,
    surface: Hsla,
    wash: Hsla,
    ink: Hsla,
    muted: Hsla,
    border: Hsla,
    cx: &mut Context<super::WorkflowStoryPage>,
) -> AnyElement {
    div()
        .mt(px(15.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child("Run surfaces"),
        )
        .children(
            items
                .iter()
                .take(20)
                .map(|item| {
                    let content = item.get("content").unwrap_or(&Value::Null);
                    let surface_id = item.get("id").and_then(Value::as_str).unwrap_or("");
                    if content.get("kind").and_then(Value::as_str) == Some("openui_interactive") {
                        return interactive
                            .get(surface_id)
                            .map(|host| div().child(host.clone()).into_any_element())
                            .unwrap_or_else(|| {
                                div()
                                    .child("Loading interactive visual…")
                                    .into_any_element()
                            });
                    }
                    let mut remaining = 128;
                    div()
                        .p(px(13.0))
                        .rounded(px(10.0))
                        .bg(wash)
                        .border_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(div().text_size(px(10.0)).text_color(muted).child(
                            SharedString::from(format!("{} supplied · revision {}",
                        item.pointer("/provenance/kind").and_then(Value::as_str).unwrap_or("agent"),
                        item.get("revision").and_then(Value::as_i64).unwrap_or(0))),
                        ))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(ink)
                                .child(text(content, "title")),
                        )
                        .child(render_node(
                            content.get("tree").unwrap_or(&Value::Null),
                            1,
                            &mut remaining,
                            surface,
                            wash,
                            ink,
                            muted,
                            border,
                            surface_id,
                            cx,
                        ))
                        .into_any_element()
                })
                .collect::<Vec<_>>(),
        )
        .bg(surface)
        .into_any_element()
}
