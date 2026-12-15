//! Native task reader. All task truth comes from the authenticated, scoped
//! Company OS record projection; selecting a task does not start or mutate it.

use chrono::{DateTime, Local, Utc};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, FontWeight, KeyDownEvent, Render, Role,
    SharedString, Task, Window, div, prelude::*, px,
};
use zeron_rpc::{COMPANY_TASK_DETAIL_SCHEMA, CompanyTaskDetail, RpcError, methods};

use super::task_workspace::{self, TaskWorkspaceBookmark, TaskWorkspaceView};
use crate::markdown::parse_full;
use crate::markdown::parser::{Block, BlockTree, InlineRun};
use crate::markdown::render::{RenderOptions, render_tree};
use crate::state::AppState;
use crate::theme::Theme;

#[derive(Debug, Clone)]
pub enum TaskDetailEvent {
    Back,
    OpenRun(String),
}

impl EventEmitter<TaskDetailEvent> for TaskDetailPage {}

pub struct TaskDetailPage {
    state: Entity<AppState>,
    task_id: String,
    detail: Option<CompanyTaskDetail>,
    loading: bool,
    error: Option<TaskReadError>,
    loaded_at: Option<DateTime<Utc>>,
    load_task: Option<Task<()>>,
    back_focus: FocusHandle,
    back_label: &'static str,
    focus_pending: bool,
    workspace: Option<TaskWorkspaceBookmark>,
    workspace_error: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskReadError {
    Connection,
    Access,
    Missing,
    Invalid,
    TooLarge,
    UpdateRequired,
    Unavailable,
}

impl TaskReadError {
    fn title(self) -> &'static str {
        match self {
            Self::Connection => "Company OS is not connected",
            Self::Access => "Access to this task is required",
            Self::Missing => "This task is no longer available",
            Self::Invalid => "This task could not be verified",
            Self::TooLarge => "This task is too large to display",
            Self::UpdateRequired => "The Company OS runtime needs an update",
            Self::Unavailable => "This task could not be loaded",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Connection => "Reconnect to Company OS, then try again.",
            Self::Access => {
                "Check that your Company OS account has access to this company, then retry."
            }
            Self::Missing => "Go back to the task list to choose a current task.",
            Self::Invalid => {
                "The returned record did not match this task or company. Go back to the task list and try again."
            }
            Self::TooLarge => {
                "The saved record exceeds the desktop reader's limit. Its data remains in Company OS."
            }
            Self::UpdateRequired => {
                "Update the connected Company OS runtime to use the task reader, then retry."
            }
            Self::Unavailable => "Company OS could not return the task. Try again in a moment.",
        }
    }
}

/// Do not render arbitrary RPC transport errors: they can include URLs or
/// server diagnostics. Only known failures become user-facing descriptions.
fn read_error(error: RpcError) -> TaskReadError {
    match error {
        RpcError::Closed | RpcError::Transport(_) => TaskReadError::Connection,
        RpcError::Capability(_) => TaskReadError::UpdateRequired,
        RpcError::UnknownMethod(_) => TaskReadError::UpdateRequired,
        RpcError::BadParams(_) => TaskReadError::Invalid,
        RpcError::Failed(message) => match message.as_str() {
            "Company OS connection is unavailable" => TaskReadError::Connection,
            "Company OS access is required to read this record" => TaskReadError::Access,
            "This record is no longer available in this company" => TaskReadError::Missing,
            "Company OS returned an invalid record"
            | "Company OS company binding is invalid"
            | "Company OS returned a record outside this task or company" => TaskReadError::Invalid,
            "This record is too large for the desktop reader" => TaskReadError::TooLarge,
            _ if message.starts_with("unknown method:") => TaskReadError::UpdateRequired,
            _ => TaskReadError::Unavailable,
        },
    }
}

#[derive(Clone, Copy)]
enum Control {
    Back,
    Refresh,
    Park,
    View(TaskWorkspaceView),
}

impl TaskDetailPage {
    pub fn new(state: Entity<AppState>, task_id: String, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            state,
            task_id,
            detail: None,
            loading: false,
            error: None,
            loaded_at: None,
            load_task: None,
            back_focus: cx.focus_handle(),
            back_label: "Back to tasks",
            focus_pending: true,
            workspace: None,
            workspace_error: None,
        };
        page.load(cx);
        page
    }

    pub(crate) fn with_back_label(mut self, label: &'static str) -> Self {
        self.back_label = label;
        self
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some(TaskReadError::Connection);
            cx.notify();
            return;
        };
        let task_id = self.task_id.clone();
        self.loading = true;
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::READ_COMPANY_TASK_DETAIL,
                    serde_json::json!({"taskId": task_id}),
                )
                .await
                .map_err(read_error)
                .and_then(|value| decode_task_detail(value, &task_id));
            this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(detail) => {
                        if page.workspace.as_ref().is_none_or(|saved| saved.company_id != detail.company_id) {
                            page.workspace = match page.state.read(cx).data_dir.as_deref() {
                                Some(directory) => match task_workspace::load(directory, &detail.company_id, &detail.task_id) {
                                    Ok(saved) => saved,
                                    Err(_) => {
                                        page.workspace_error = Some("The saved view could not be loaded. Your task records remain available.");
                                        None
                                    }
                                },
                                None => None,
                            }.or_else(|| Some(TaskWorkspaceBookmark::from_detail(&detail, TaskWorkspaceView::Brief)));
                        }
                        if let Some(workspace) = page.workspace.as_mut() {
                            workspace.observe(&detail);
                        }
                        page.detail = Some(detail);
                        page.loaded_at = Some(Utc::now());
                    }
                    Err(error) => page.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn activate(&mut self, control: Control, cx: &mut Context<Self>) {
        match control {
            Control::Back => cx.emit(TaskDetailEvent::Back),
            Control::Refresh => self.load(cx),
            Control::Park => {
                if let Some(workspace) = self.workspace.as_ref() {
                    let mut next = workspace.clone();
                    next.parked = !next.parked;
                    self.save_workspace(next, cx);
                }
            }
            Control::View(view) => {
                if let Some(workspace) = self.workspace.as_ref() {
                    let mut next = workspace.clone();
                    next.view = view;
                    self.save_workspace(next, cx);
                }
            }
        }
    }

    fn save_workspace(&mut self, next: TaskWorkspaceBookmark, cx: &mut Context<Self>) {
        self.workspace_error = match (self.state.read(cx).data_dir.as_deref(), &mut self.workspace)
        {
            (Some(directory), Some(bookmark)) => {
                task_workspace::commit(directory, bookmark, next).err().map(
                    |_| "This view could not be saved on this device. Keep it open and try again.",
                )
            }
            _ => Some("Device storage is unavailable; this view will not survive restart."),
        };
        cx.notify();
    }

    fn control(
        &self,
        id: &'static str,
        label: &'static str,
        control: Control,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let disabled = matches!(control, Control::Refresh) && self.loading;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .tab_index(if matches!(control, Control::Back) {
                0
            } else {
                1
            })
            .when(matches!(control, Control::Back), |el| {
                el.track_focus(&self.back_focus)
            })
            .min_h(px(36.0))
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .flex()
            .items_center()
            .gap(px(7.0))
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text)
            .focus_visible(|style| style.border_color(theme.accent).bg(theme.element_hover))
            .when(disabled, |el| el.opacity(0.55))
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(|style| style.bg(theme.element_hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(control, cx)))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.activate(control, cx);
                        }
                    }))
            })
            .when(matches!(control, Control::Back | Control::Refresh), |el| {
                el.child(
                    crate::icons::icon(if matches!(control, Control::Back) {
                        crate::icons::ARROW_LEFT
                    } else {
                        crate::icons::REFRESH
                    })
                    .size(px(14.0))
                    .text_color(theme.text_muted),
                )
            })
            .child(label)
            .into_any_element()
    }

    fn render_detail(
        &self,
        detail: &CompanyTaskDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let (status, status_color) = task_status(&detail.state, &theme);
        let due = detail.due_at.as_deref().and_then(local_date);
        let overdue = due_is_overdue(detail, Utc::now());
        let view = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.view)
            .unwrap_or_default();
        let specification = detail
            .specification
            .as_deref()
            .map(|source| {
                let tree = specification_tree(source);
                let options = RenderOptions::settled(SharedString::from(format!(
                    "task-specification-{}",
                    detail.task_id
                )));
                render_tree(&tree, &options, &theme, window, &|_| None)
            })
            .unwrap_or_else(|| {
                div()
                    .text_size(px(14.0))
                    .line_height(px(22.0))
                    .text_color(theme.text_muted)
                    .child("No task brief has been saved yet. Success criteria are not available in this record.")
                    .into_any_element()
            });
        let run = match &detail.run {
            Some(run) => {
                let (label, color) = run_status(&run.status, &theme);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(9.0))
                    .child(
                        div()
                            .text_size(px(16.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(color)
                            .child(label),
                    )
                    .when_some(
                        run.updated_at.as_deref().and_then(local_date),
                        |el, date| el.child(detail_line("Last activity", &date, &theme)),
                    )
                    .when_some(
                        run.finished_at.as_deref().and_then(local_date),
                        |el, date| el.child(detail_line("Finished", &date, &theme)),
                    )
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child("A finished run records execution, not proof that your goal was achieved. Compare the saved brief with the delivered work and its checks before accepting the outcome."))
                    .when_some(run.run_id.clone(), |el, run_id| {
                        let key_id = run_id.clone();
                        el.child(div().id("task-open-recorded-run").role(Role::Button).tab_index(0)
                            .aria_label("Review recorded run in Workflows").px(px(12.0)).py(px(9.0)).rounded(px(6.0))
                            .bg(theme.element_hover).text_size(px(13.0)).cursor_pointer()
                            .hover(|s| s.bg(theme.element_active)).focus_visible(|s| s.bg(theme.element_active))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(TaskDetailEvent::OpenRun(run_id.clone()))))
                            .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation(); cx.emit(TaskDetailEvent::OpenRun(key_id.clone()));
                                }
                            })).child("Review recorded run →"))
                    })
                    .when(run.run_id.is_some(), |el| el.child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child("Opens this run in Workflows. Use Conversation for recorded messages and Receipts & approvals for evidence references and current approval controls. These records may not include the delivered work or its verification.")))
                    .when(run.run_id.is_none(), |el| el.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                        .child("No run link was supplied for this record.")))
                    .into_any_element()
            }
            None => div()
                .text_size(px(14.0))
                .line_height(px(22.0))
                .text_color(theme.text_muted)
                .child("No agent run has been recorded for this task. A delivered result and verification are not available here yet.")
                .into_any_element(),
        };

        div()
            .w_full().min_w_0().flex().flex_col().gap(px(24.0))
            .p(px(24.0)).rounded(px(12.0)).bg(theme.surface).border_1().border_color(theme.border)
            .child(
                div().flex().flex_col().gap(px(10.0))
                    .when_some(detail.display_number, |el, number| {
                        el.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                            .child(SharedString::from(format!("Company OS · Task {number}"))))
                    })
                    .child(div().id("task-detail-title").role(Role::Heading).aria_level(1)
                        .aria_label(SharedString::from(detail.title.clone()))
                        .text_size(px(24.0)).line_height(px(31.0)).font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text).child(SharedString::from(detail.title.clone())))
                    .child(div().flex().flex_wrap().items_center().gap(px(8.0))
                        .child(div().text_size(px(13.0)).text_color(theme.text_muted).child("Task status"))
                        .child(div().px(px(8.0)).py(px(4.0)).rounded(px(5.0)).bg(status_color.opacity(0.10))
                            .text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(status_color).child(status)))
            )
            .when(detail.requires_human, |el| {
                el.child(div().id("task-human-review").role(Role::Note)
                    .aria_label("This task is marked for human review")
                    .py(px(12.0)).px(px(14.0)).rounded(px(7.0)).bg(theme.warning.opacity(0.10))
                    .text_size(px(14.0)).line_height(px(21.0)).text_color(theme.text)
                    .child("This task is marked for human review. When a run link is available, review it in Workflows for any current approval; this flag alone does not confirm that an approval is pending."))
            })
            .child(div().flex().flex_wrap().gap(px(20.0)).py(px(18.0)).border_y_1().border_color(theme.border)
                .child(metadata("Owner", detail.owner.as_deref().unwrap_or("Unassigned"), theme.text, &theme))
                .child(metadata(if overdue { "Due · overdue" } else { "Due date" }, due.as_deref().unwrap_or("No due date"),
                    if overdue { theme.warning } else { theme.text }, &theme)))
            .child(div().flex().flex_wrap().gap(px(8.0))
                .children(TaskWorkspaceView::ALL.into_iter().map(|tab| {
                    let id = match tab {
                        TaskWorkspaceView::Brief => "task-view-brief",
                        TaskWorkspaceView::Run => "task-view-run",
                        TaskWorkspaceView::Evidence => "task-view-evidence",
                    };
                    div().when(view == tab, |el| el.border_b_2().border_color(theme.accent))
                        .child(self.control(id, tab.label(), Control::View(tab), cx))
                })))
            .when(view == TaskWorkspaceView::Brief, |el| el.child(div().w_full().min_w_0().flex().flex_col().gap(px(14.0))
                .child(section_title("Saved brief · intended outcome", &theme))
                .child(specification)
                .when(detail.specification_truncated, |el| {
                    el.child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
                        .child("Showing the first part of this specification. The complete text remains in Company OS."))
                })))
            .when(view == TaskWorkspaceView::Run, |el| el.child(div().pt(px(22.0)).border_t_1().border_color(theme.border)
                .flex().flex_col().gap(px(14.0))
                .child(section_title("Outcome review · latest recorded run", &theme))
                .child(run)))
            .when(view == TaskWorkspaceView::Evidence, |el| {
                el.child(div().flex().flex_col().gap(px(12.0))
                    .child(section_title("Saved record references", &theme))
                    .child(detail_line("Task", &detail.task_id, &theme))
                    .child(detail_line("Company", &detail.company_id, &theme))
                    .child(div().text_size(px(13.0)).line_height(px(20.0)).text_color(theme.text_muted)
                        .child("The recorded run opens conversation, receipts, approvals and trace evidence in Workflows. This task record does not supply artifact references for comparison."))
                    .when_some(self.workspace.as_ref().and_then(|saved| saved.run_id.clone()), |el, run_id| {
                        let key_id = run_id.clone();
                        el.child(detail_line("Saved run", &run_id, &theme))
                            .child(div().id("task-open-saved-run").role(Role::Button).tab_index(0)
                                .aria_label("Open saved run references").px(px(12.0)).py(px(9.0)).rounded(px(6.0))
                                .bg(theme.element_hover).cursor_pointer().text_size(px(13.0))
                                .on_click(cx.listener(move |_, _, _, cx| cx.emit(TaskDetailEvent::OpenRun(run_id.clone()))))
                                .on_key_down(cx.listener(move |_, event: &KeyDownEvent, _, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                        cx.stop_propagation(); cx.emit(TaskDetailEvent::OpenRun(key_id.clone()));
                                    }
                                })).child("Open saved run references →"))
                    }))
            })
            .child(div().text_size(px(12.0)).text_color(theme.text_muted)
                .child(SharedString::from(format!("Source: Company OS · {} · Times are local.", detail.task_id))))
            .into_any_element()
    }
}

impl Render for TaskDetailPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        if self.focus_pending {
            window.focus(&self.back_focus, cx);
            self.focus_pending = false;
        }
        let parked = self
            .workspace
            .as_ref()
            .is_some_and(|workspace| workspace.parked);
        let body = match &self.detail {
            Some(_) if parked => div().p(px(24.0)).rounded(px(12.0)).bg(theme.surface)
                .flex().flex_col().gap(px(12.0))
                .child(section_title("Task view parked", &theme))
                .child(div().text_size(px(14.0)).line_height(px(21.0)).text_color(theme.text_muted)
                    .child("The selected view and record references are saved on this device. Parking changes the view only. The task continues under its existing execution policy."))
                .child(self.control("task-restore-workspace", "Restore view", Control::Park, cx))
                .into_any_element(),
            Some(detail) => self.render_detail(detail, window, cx),
            None if self.loading => div()
                .py(px(28.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .text_color(theme.text)
                        .child("Loading task…"),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(theme.text_muted)
                        .child("Getting the latest details from Company OS."),
                )
                .into_any_element(),
            None => div().into_any_element(),
        };

        div()
            .id("company-task-detail")
            .role(Role::Main)
            .aria_label("Task details")
            .tab_group()
            .size_full().min_w_0().min_h_0().flex().flex_col()
            .pt(px(Theme::TITLEBAR_HEIGHT))
            .bg(theme.bg)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => { cx.stop_propagation(); cx.emit(TaskDetailEvent::Back); }
                    "tab" => {
                        cx.stop_propagation();
                        if event.keystroke.modifiers.shift { window.focus_prev(cx); }
                        else { window.focus_next(cx); }
                    }
                    _ => {}
                }
            }))
            .child(div().flex().items_center().justify_between().gap(px(12.0)).px(px(20.0)).py(px(12.0))
                .border_b_1().border_color(theme.border)
                .child(self.control("task-back", self.back_label, Control::Back, cx))
                .child(div().flex().gap(px(8.0))
                    .when(self.workspace.is_some(), |el| el.child(self.control("task-park-workspace",
                        if parked { "Restore view" } else { "Park view" }, Control::Park, cx)))
                    .child(self.control("task-refresh", if self.loading { "Refreshing…" } else { "Refresh" }, Control::Refresh, cx))))
            .child(div().id("task-detail-scroll").flex_1().min_h_0().min_w_0().overflow_y_scroll()
                .px(px(24.0)).pt(px(24.0)).pb(px(40.0))
                .child(div().w_full().max_w(px(820.0)).mx_auto().min_w_0().flex().flex_col().gap(px(22.0))
                    .when_some(self.workspace_error, |el, message| el.child(div().id("task-workspace-error").role(Role::Alert)
                        .text_size(px(13.0)).text_color(theme.warning).child(message)))
                    .when_some(self.error, |el, error| {
                        el.child(div().id("task-read-error").role(Role::Alert)
                            .aria_label(error.title()).aria_description(error.message())
                            .p(px(16.0)).rounded(px(8.0)).border_1().border_color(theme.border_strong)
                            .bg(theme.surface).flex().flex_col().gap(px(10.0))
                            .child(div().text_size(px(16.0)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(error.title()))
                            .child(div().text_size(px(14.0)).line_height(px(21.0)).text_color(theme.text_muted).child(error.message()))
                            .when(self.detail.is_some(), |el| el.child(div().text_size(px(12.0)).text_color(theme.warning)
                                .child("Showing the last loaded details below. They may have changed.")))
                            .child(div().flex().child(self.control("task-retry", "Try again", Control::Refresh, cx))))
                    })
                    .when_some(self.loaded_at, |el, date| {
                        el.child(div().text_size(px(12.0)).text_color(theme.text_muted)
                            .child(SharedString::from(format!("Updated {}", date.with_timezone(&Local).format("%-I:%M %p")))))
                    })
                    .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(theme.text_muted)
                        .child("Refresh and Try again reload this task record. They do not restart work or submit a decision."))
                    .child(body)))
    }
}

fn decode_task_detail(
    value: serde_json::Value,
    task_id: &str,
) -> Result<CompanyTaskDetail, TaskReadError> {
    let detail: CompanyTaskDetail =
        serde_json::from_value(value).map_err(|_| TaskReadError::Invalid)?;
    let expected = uuid::Uuid::parse_str(task_id).map_err(|_| TaskReadError::Invalid)?;
    let returned = uuid::Uuid::parse_str(&detail.task_id).map_err(|_| TaskReadError::Invalid)?;
    let company = uuid::Uuid::parse_str(&detail.company_id).map_err(|_| TaskReadError::Invalid)?;
    if detail.schema != COMPANY_TASK_DETAIL_SCHEMA
        || expected != returned
        || returned.is_nil()
        || company.is_nil()
    {
        return Err(TaskReadError::Invalid);
    }
    Ok(detail)
}

fn local_date(value: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(value).ok().map(|date| {
        date.with_timezone(&Local)
            .format("%b %-d, %Y at %-I:%M %p")
            .to_string()
    })
}

fn due_is_overdue(detail: &CompanyTaskDetail, now: DateTime<Utc>) -> bool {
    !matches!(
        detail.state.as_str(),
        "done" | "completed" | "complete" | "closed" | "cancelled" | "canceled"
    ) && detail
        .due_at
        .as_deref()
        .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
        .is_some_and(|date| date < now)
}

fn task_status(state: &str, theme: &Theme) -> (&'static str, gpui::Hsla) {
    match state {
        "open" => ("Open", theme.accent),
        "queued" | "pending" => ("Queued", theme.text_muted),
        "active" | "in_progress" => ("In progress", theme.accent),
        "blocked" => ("Blocked", theme.warning),
        "requires_human" => ("Needs human review", theme.warning),
        "waiting_admin" => ("Waiting for administrator", theme.warning),
        "close_pending" => ("Completion pending review", theme.warning),
        "paused" | "parked" => ("Paused", theme.text_muted),
        "done" | "completed" | "complete" | "closed" => ("Complete", theme.success),
        "cancelled" | "canceled" => ("Cancelled", theme.text_muted),
        "failed" | "error" => ("Needs attention", theme.danger),
        _ => ("Status unavailable", theme.text_muted),
    }
}

fn run_status(state: &str, theme: &Theme) -> (&'static str, gpui::Hsla) {
    match state {
        "queued" | "pending" => ("Waiting to start", theme.text_muted),
        "starting" => ("Starting", theme.accent),
        "running" => ("Running", theme.accent),
        "success" | "succeeded" | "completed" => ("Finished", theme.success),
        "failed" | "error" => ("Failed", theme.danger),
        "cancelled" | "canceled" => ("Cancelled", theme.text_muted),
        "paused" | "parked" => ("Paused", theme.text_muted),
        "blocked" => ("Blocked", theme.warning),
        "requires_human" => ("Waiting for human review", theme.warning),
        "timeout" | "timed_out" => ("Timed out", theme.warning),
        "settlement_pending" => ("Final outcome pending", theme.warning),
        "reclaimed" => ("Reclaimed after interruption", theme.warning),
        "abandoned" => ("Stopped before completion", theme.warning),
        _ => ("Run status unavailable", theme.text_muted),
    }
}

fn section_title(title: &'static str, theme: &Theme) -> AnyElement {
    div()
        .text_size(px(16.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.text)
        .child(title)
        .into_any_element()
}

fn metadata(label: &'static str, value: &str, color: gpui::Hsla, theme: &Theme) -> AnyElement {
    div()
        .min_w(px(190.0))
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child(label),
        )
        .child(
            div()
                .text_size(px(14.0))
                .line_height(px(21.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}

fn detail_line(label: &'static str, value: &str, theme: &Theme) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap(px(8.0))
        .text_size(px(13.0))
        .line_height(px(20.0))
        .child(div().text_color(theme.text_muted).child(label))
        .child(
            div()
                .text_color(theme.text)
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}

/// Specifications are documents, not a source of executable UI or arbitrary
/// record links. Keep markdown formatting, but show link labels as plain text.
fn specification_tree(source: &str) -> BlockTree {
    let mut tree = parse_full(source);
    for top in &mut tree.blocks {
        plain_document_block(&mut std::sync::Arc::make_mut(top).block);
    }
    tree
}

fn plain_document_block(block: &mut Block) {
    fn unlink(runs: &mut [InlineRun]) {
        for run in runs {
            run.style.link = None;
            run.style.citation = None;
        }
    }
    match block {
        Block::Paragraph { runs } | Block::Heading { runs, .. } => unlink(runs),
        Block::BlockQuote { children } => {
            for child in children {
                plain_document_block(child);
            }
        }
        Block::List { items, .. } => {
            for item in items {
                for child in item {
                    plain_document_block(child);
                }
            }
        }
        Block::TaskList { items, .. } => {
            for item in items {
                for child in &mut item.content {
                    plain_document_block(child);
                }
            }
        }
        Block::Table { header, rows, .. } => {
            for cell in header {
                unlink(cell);
            }
            for row in rows {
                for cell in row {
                    unlink(cell);
                }
            }
        }
        Block::InlineCitations { body, .. } => {
            unlink(body);
            *block = Block::Paragraph { runs: body.clone() };
        }
        Block::WebSearch { query, sources, .. } => {
            let mut text = query.clone();
            for source in sources {
                text.push_str("\n");
                text.push_str(&source.title);
            }
            *block = Block::Paragraph {
                runs: vec![InlineRun {
                    text,
                    style: Default::default(),
                }],
            };
        }
        Block::CodeBlock { .. } | Block::DataTable { .. } | Block::Rule => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_rpc::CompanyTaskRunSummary;

    fn detail() -> CompanyTaskDetail {
        CompanyTaskDetail {
            schema: COMPANY_TASK_DETAIL_SCHEMA.into(),
            company_id: "00000000-0000-0000-0000-000000000001".into(),
            task_id: "00000000-0000-0000-0000-000000000002".into(),
            display_number: Some(46),
            title: "Monthly owner report".into(),
            specification: None,
            specification_truncated: false,
            owner: None,
            state: "in_progress".into(),
            requires_human: false,
            due_at: Some("2026-09-01T00:00:00Z".into()),
            run: Some(CompanyTaskRunSummary {
                run_id: None,
                status: "running".into(),
                updated_at: None,
                finished_at: None,
            }),
        }
    }

    #[test]
    fn task_reader_rejects_wrong_selection_or_schema() {
        let task = detail();
        let value = serde_json::to_value(&task).unwrap();
        assert_eq!(
            decode_task_detail(value.clone(), &task.task_id).unwrap(),
            task
        );
        assert_eq!(
            decode_task_detail(value.clone(), &task.company_id),
            Err(TaskReadError::Invalid)
        );
        let mut wrong_schema = value;
        wrong_schema["schema"] = serde_json::json!("unsupported");
        assert_eq!(
            decode_task_detail(wrong_schema, &task.task_id),
            Err(TaskReadError::Invalid)
        );
    }

    #[test]
    fn completed_and_cancelled_tasks_are_not_overdue() {
        let mut task = detail();
        let now = DateTime::parse_from_rfc3339("2026-09-07T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(due_is_overdue(&task, now));
        for state in ["done", "cancelled", "completed", "canceled"] {
            task.state = state.into();
            assert!(
                !due_is_overdue(&task, now),
                "{state} must not create overdue pressure"
            );
        }
    }

    #[test]
    fn task_reader_errors_do_not_render_transport_diagnostics() {
        assert_eq!(
            read_error(RpcError::Transport(
                "https://private.invalid/?token=secret".into()
            )),
            TaskReadError::Connection
        );
        assert_eq!(
            read_error(RpcError::Failed(
                "private database failure password=secret".into()
            )),
            TaskReadError::Unavailable
        );
        assert_eq!(
            read_error(RpcError::Failed(
                "This record is no longer available in this company".into()
            )),
            TaskReadError::Missing
        );
    }

    #[test]
    fn task_specification_keeps_formatting_without_executable_links() {
        let tree = specification_tree(
            "## Report\n\n**Review** the [owner report](file:///private/company) and [portal](https://example.invalid/?token=secret).",
        );
        assert!(matches!(tree.blocks[0].block, Block::Heading { .. }));
        let Block::Paragraph { runs } = &tree.blocks[1].block else {
            panic!("expected readable paragraph")
        };
        assert!(
            runs.iter()
                .any(|run| run.style.bold && run.text == "Review")
        );
        assert!(runs.iter().all(|run| run.style.link.is_none()));
        assert!(runs.iter().any(|run| run.text.contains("owner report")));
    }
}
