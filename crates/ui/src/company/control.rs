//! Native control is an evidence projection of the shared Company OS action system.
//! Nothing here owns a service, credential, task, or execution ledger.
use super::*;
use serde_json::Value;

const DIMENSIONS: [(&str, &str); 6] = [
    ("service_health", "Service health"),
    ("company_login", "Company login"),
    ("selected_company", "Selected company"),
    ("provider_account", "Provider account"),
    ("model_access", "Model access"),
    ("worker_credentials", "Worker credentials"),
];

#[derive(Default)]
pub(super) struct ControlState {
    snapshot: Option<Value>,
    pending: Option<String>,
    outcome: Option<String>,
    error: Option<String>,
    task: Option<Task<()>>,
    expanded: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ReadinessRow {
    label: String,
    status: String,
    detail: String,
    source: Option<String>,
}

fn readiness_rows(snapshot: Option<&Value>) -> Vec<ReadinessRow> {
    DIMENSIONS
        .iter()
        .map(|(id, label)| {
            let check = snapshot
                .and_then(|v| v.get("checks"))
                .and_then(Value::as_array)
                .and_then(|checks| {
                    checks
                        .iter()
                        .find(|check| check.get("id").and_then(Value::as_str) == Some(id))
                });
            let status = check
                .and_then(|v| v.get("status"))
                .and_then(Value::as_str)
                .filter(|status| matches!(*status, "verified" | "failed" | "unknown"))
                .unwrap_or("unknown");
            ReadinessRow {
                label: (*label).to_owned(),
                status: status.to_owned(),
                detail: check
                    .and_then(|v| v.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Not observed in this context")
                    .to_owned(),
                source: check
                    .and_then(|v| v.pointer("/evidence/source"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }
        })
        .collect()
}

/// A successful transport or login exit never establishes a successful chat.
fn completed_snapshot(value: &Value, action: &str) -> Result<Option<Value>, String> {
    if value.get("schema").and_then(Value::as_str) != Some("hsm.company_os.action_completion.v1")
        || value.get("action").and_then(Value::as_str) != Some(action)
        || value
            .get("operationId")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err("Shared action returned no verifiable completion receipt".to_owned());
    }
    if value.get("status").and_then(Value::as_str) != Some("succeeded") {
        return Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Company OS action failed")
            .to_owned());
    }
    if action == "workspace.start" {
        if value
            .pointer("/data/runtime_ready")
            .and_then(Value::as_bool)
            != Some(true)
            || value.get("evidence").and_then(Value::as_str) != Some("runtime_ready")
        {
            return Err("Workspace action finished without verified runtime readiness".to_owned());
        }
        return Ok(None);
    }
    let data = value
        .get("data")
        .filter(|data| {
            data.get("schema").and_then(Value::as_str)
                == Some("hsm.company_os.workspace_readiness.v1")
        })
        .ok_or_else(|| "Refresh returned no readiness snapshot".to_owned())?;
    Ok(Some(data.clone()))
}

impl CompanyHomePage {
    /// Palette and buttons call exactly the same fixed shared operation.
    pub(crate) fn invoke_control_action(&mut self, action: &str, cx: &mut Context<Self>) {
        if !matches!(action, "cockpit.refresh" | "workspace.start")
            || self.control.pending.is_some()
        {
            return;
        }
        self.workspace_visible = true;
        self.overview_open = true;
        self.memory_details_open = true;
        if self.state.read(cx).workspace_scope == Some(zeron_proto::WorkspaceScope::Synced) {
            self.control.error =
                Some("Workspace control is available only on a device-local workspace".to_owned());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.control.error = Some("Company OS engine is not connected".to_owned());
            cx.notify();
            return;
        };
        let action = action.to_owned();
        self.control.pending = Some(action.clone());
        self.control.error = None;
        self.control.expanded = true;
        self.control.task = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = client
                .call(
                    methods::INVOKE_COMPANY_CONTROL_ACTION,
                    serde_json::json!({"action": action}),
                )
                .await
                .map_err(|error| error.to_string())
                .and_then(|value| {
                    completed_snapshot(&value, &action).map(|snapshot| (value, snapshot))
                });
            let result = match result {
                Ok((receipt, None)) => {
                    let refresh = client
                        .call(methods::READ_COMPANY_CONTROL, serde_json::json!({}))
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|value| completed_snapshot(&value, "cockpit.refresh"));
                    refresh.map(|snapshot| (receipt, snapshot))
                }
                other => other,
            };
            this.update(cx, |page, cx| {
                page.control.pending = None;
                match result {
                    Ok((receipt, snapshot)) => {
                        page.control.snapshot = snapshot;
                        page.control.outcome = Some(format!(
                            "{} completed · operation {} · chat reply remains unverified",
                            action,
                            receipt
                                .get("operationId")
                                .and_then(Value::as_str)
                                .unwrap_or("unavailable")
                        ));
                        page.load(cx);
                    }
                    Err(error) => {
                        page.control.snapshot = None;
                        page.control.error = Some(error);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn render_control(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let pending = self.control.pending.clone();
        let local_control =
            self.state.read(cx).workspace_scope != Some(zeron_proto::WorkspaceScope::Synced);
        let snapshot = self.control.snapshot.as_ref();
        let ready = snapshot
            .and_then(|v| v.get("ready"))
            .and_then(Value::as_bool)
            == Some(true);
        let runtime_ready = snapshot
            .and_then(|v| v.get("runtimeReady"))
            .and_then(Value::as_bool)
            == Some(true);
        let checked_at = snapshot
            .and_then(|value| value.get("checkedAt"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let rows = readiness_rows(snapshot);
        let recovery = snapshot
            .and_then(|v| v.get("recovery"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let button = |id: &'static str,
                      label: &'static str,
                      action: &'static str,
                      cx: &mut Context<Self>| {
            div()
                .id(id)
                .role(gpui::Role::Button)
                .aria_label(label)
                .tab_index(0)
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .bg(theme.element_hover)
                .text_size(px(12.0))
                .when(pending.is_none(), |el| el.cursor_pointer())
                .on_click(cx.listener(move |this, _, _, cx| this.invoke_control_action(action, cx)))
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        this.invoke_control_action(action, cx);
                    }
                }))
                .child(label)
        };
        div()
            .id("company-control")
            .mt(px(20.0))
            .p(px(16.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().flex_1().text_size(px(14.0)).child(if ready {
                        "Workspace verified"
                    } else if runtime_ready {
                        "Services available · account checks need attention"
                    } else {
                        "Workspace readiness"
                    }))
                    .when(local_control, |el| el.child(button(
                        "company-control-refresh", "Refresh cockpit", "cockpit.refresh", cx,
                    )).child(button(
                        "company-control-start", "Start workspace", "workspace.start", cx,
                    ))),
            )
            .when(!local_control, |el| el.child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Readiness actions require a device-local workspace; task projections remain available.")))
            .when_some(checked_at, |el, checked_at| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme.text_muted)
                        .child(format!("Observed: {checked_at}")),
                )
            })
            .when_some(pending, |el, action| {
                el.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(format!("Awaiting {action} completion…")),
                )
            })
            .when_some(self.control.error.clone(), |el, error| {
                el.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .child(
                div()
                    .id("company-control-details")
                    .role(gpui::Role::Button)
                    .aria_label("Toggle readiness details")
                    .tab_index(0)
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(theme.text_muted)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.control.expanded = !this.control.expanded;
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.control.expanded = !this.control.expanded;
                            cx.notify();
                        }
                    }))
                    .child(if self.control.expanded {
                        "Hide checks ↑"
                    } else {
                        "Show all six checks ↓"
                    }),
            )
            .when(self.control.expanded, |el| {
                el.children(rows.into_iter().map(|row| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .text_size(px(12.0))
                        .child(div().child(format!("{} · {}", row.label, row.status)))
                        .child(div().text_color(theme.text_muted).child(row.detail))
                        .when_some(row.source, |el, source| {
                            el.child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.text_muted)
                                    .child(format!("Evidence: {source}")),
                            )
                        })
                }))
                .children(recovery.into_iter().map(|item| {
                    let message = item
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Recovery observation unavailable");
                    let pid = item
                        .get("ownerPid")
                        .and_then(Value::as_u64)
                        .map(|pid| format!("PID {pid}"))
                        .unwrap_or_else(|| "owner unverified".to_owned());
                    let services = item
                        .get("affectedServices")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    let action = item
                        .get("permittedAction")
                        .and_then(Value::as_str)
                        .unwrap_or("inspect");
                    let trace = item
                        .get("traceRef")
                        .or_else(|| item.get("path"))
                        .and_then(Value::as_str);
                    div()
                        .border_t_1()
                        .border_color(theme.border)
                        .pt(px(8.0))
                        .text_size(px(11.0))
                        .text_color(theme.text_muted)
                        .child(format!(
                            "{message} · {pid} · affects {services} · next: {action}"
                        ))
                        .when_some(trace, |el, trace| {
                            el.child(div().child(format!("Evidence: {trace}")))
                        })
                }))
            })
            .when_some(self.control.outcome.clone(), |el, outcome| {
                el.child(
                    div()
                        .text_size(px(10.0))
                        .text_color(theme.text_muted)
                        .child(outcome),
                )
            })
            .child(self.render_record_board(cx))
            .child(self.render_parked_task_views(cx))
            .into_any_element()
    }

    fn render_parked_task_views(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let parked = match (self.state.read(cx).data_dir.as_deref(), self.home.as_ref()) {
            (Some(directory), Some(home)) => {
                task_workspace::parked_workspaces(directory, &home.company_id)
            }
            _ => Ok(Vec::new()),
        };
        let (bookmarks, error) = match parked {
            Ok(bookmarks) => (bookmarks, None),
            Err(_) => (Vec::new(), Some("Saved task views could not be read")),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(px(12.0))
            .when(!bookmarks.is_empty(), |el| {
                el.child("Parked task views · execution is unchanged")
            })
            .when_some(error, |el, error| {
                el.child(div().text_color(theme.danger).child(error))
            })
            .children(bookmarks.into_iter().map(|bookmark| {
                let task_id = bookmark.task_id.clone();
                let keyboard_id = task_id.clone();
                div()
                    .id(SharedString::from(format!("parked-task-{task_id}")))
                    .role(gpui::Role::Button)
                    .aria_label(format!("Open parked task {}", bookmark.title))
                    .tab_index(0)
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_task(task_id.clone(), cx)),
                    )
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.select_task(keyboard_id.clone(), cx);
                        }
                    }))
                    .child(format!("{} · {} →", bookmark.title, bookmark.view.label()))
            }))
            .into_any_element()
    }

    fn render_record_board(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let Some(home) = self.home.as_ref() else {
            return div()
                .border_t_1()
                .border_color(theme.border)
                .pt(px(12.0))
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child("Task board unavailable · company records have not been loaded")
                .into_any_element();
        };
        let tasks = queue::ordered_tasks(home);
        let groups = [
            (queue::QueueGroup::NeedsYou, "Needs you"),
            (queue::QueueGroup::Review, "Review"),
            (queue::QueueGroup::InProgress, "In progress"),
            (queue::QueueGroup::Queued, "Queued"),
            (queue::QueueGroup::History, "History"),
        ];
        let total = tasks.len().max(1);
        div()
            .border_t_1()
            .border_color(theme.border)
            .pt(px(12.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .child("Task board · recorded Company OS state"),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(12.0))
                    .children(groups.into_iter().map(|(group, label)| {
                        let records = tasks
                            .iter()
                            .filter(|task| queue::queue_group(task) == group)
                            .collect::<Vec<_>>();
                        div()
                            .w(px(155.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .child(format!("{label} · {}", records.len()))
                            .child(
                                div().h(px(4.0)).w_full().bg(theme.element_hover).child(
                                    div()
                                        .h_full()
                                        .w(px(155.0 * records.len() as f32 / total as f32))
                                        .bg(theme.accent),
                                ),
                            )
                            .children(records.into_iter().take(3).map(|task| {
                                let task_id = task.task_id.clone();
                                let keyboard_task_id = task_id.clone();
                                let run_id = self.latest_run_by_task.get(&task.task_id).cloned();
                                div()
                                    .id(SharedString::from(format!("control-task-{task_id}")))
                                    .role(gpui::Role::Button)
                                    .aria_label(format!("Open task {}", task.title))
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .py(px(5.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_task(task_id.clone(), cx)
                                    }))
                                    .on_key_down(cx.listener(
                                        move |this, event: &gpui::KeyDownEvent, _, cx| {
                                            if matches!(
                                                event.keystroke.key.as_str(),
                                                "enter" | "space" | " "
                                            ) {
                                                cx.stop_propagation();
                                                this.select_task(keyboard_task_id.clone(), cx);
                                            }
                                        },
                                    ))
                                    .child(task.title.clone())
                                    .child(div().text_color(theme.text_muted).child(format!(
                                        "Owner: {}",
                                        task.assigned_agent.as_deref().unwrap_or("unassigned")
                                    )))
                                    .child(div().text_color(theme.text_muted).child(
                                        if let Some(run_id) = run_id {
                                            format!("Evidence: run {run_id}")
                                        } else {
                                            "Evidence: task record; no run recorded".to_owned()
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_color(theme.text_muted)
                                            .child("Next: inspect task"),
                                    )
                            }))
                    })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renderer_restart_has_six_unknown_checks_before_refresh() {
        let rows = readiness_rows(None);
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().all(|row| row.status == "unknown"));
    }
    #[test]
    fn transport_success_without_runtime_proof_is_not_completion() {
        let receipt = serde_json::json!({"schema":"hsm.company_os.action_completion.v1","operationId":"op", "action":"workspace.start", "status":"succeeded", "data": {"exitCode":0}});
        assert!(completed_snapshot(&receipt, "workspace.start").is_err());
    }
    #[test]
    fn quota_and_wrong_account_remain_distinct_visible_checks() {
        let snapshot = serde_json::json!({"checks":[{"id":"provider_account","status":"failed","message":"Wrong account"},{"id":"model_access","status":"failed","message":"Quota exhausted"}]});
        let rows = readiness_rows(Some(&snapshot));
        assert_eq!(rows[3].detail, "Wrong account");
        assert_eq!(rows[4].detail, "Quota exhausted");
        assert_eq!(rows[0].status, "unknown");
    }
    #[test]
    fn mismatched_action_receipt_is_rejected() {
        let receipt = serde_json::json!({"schema":"hsm.company_os.action_completion.v1","operationId":"op", "action":"workspace.start", "status":"succeeded"});
        assert!(completed_snapshot(&receipt, "cockpit.refresh").is_err());
    }
}
