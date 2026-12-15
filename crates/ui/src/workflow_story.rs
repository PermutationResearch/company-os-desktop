//! Native provider-neutral Company OS workflow graph, replay, inspector, and
//! human-decision surface. The view renders projections and server-supplied
//! legal actions only; it never infers execution or approval authority.

use serde_json::Value;
use std::time::Duration;

use company_os_viewport::{
    CompanyWorkflowDashboardProjection, CompanyWorkflowStoryProjection, WorkflowDecisionProjection,
    WorkflowFrameProjection, WorkflowNodeProjection, WorkflowTrustAxisProjection,
    inspector_items_at, layout_workflow_graph, node_status_at,
};
use gpui::{AnyElement, Context, Entity, Render, SharedString, Task, Window, div, prelude::*, px};
use zeron_rpc::methods;

use crate::company::tasks::{TaskDetailEvent, TaskDetailPage};
use crate::state::AppState;
use crate::theme::Theme;

mod presentation;
mod surfaces;
use presentation::{
    check_label, display_provider, inspector_empty_message, needs_recovery, render_review_context,
    render_run_fallback, render_run_result, runtime_label, workflow_decision_failure_message,
    workflow_load_failure_message, workflow_reconnecting_message,
};
pub(crate) use presentation::{display_time, readable_label, run_title};
use surfaces::render_surfaces;

pub struct WorkflowStoryPage {
    state: Entity<AppState>,
    dashboard: Option<CompanyWorkflowDashboardProjection>,
    workspace_tasks: Option<(String, Vec<(String, String)>)>,
    surfaces: Vec<Value>,
    interactive_surfaces: std::collections::HashMap<String, Entity<crate::openui_host::OpenUIHost>>,
    surface_task: Option<Task<()>>,
    surface_workspace_task: Option<Task<()>>,
    selected_run_id: Option<String>,
    selected_frame_id: Option<String>,
    replay_event_seq: Option<i64>,
    playing: bool,
    playback_speed: u8,
    inspector_tab: InspectorTab,
    include_future_evidence: bool,
    run_checks_open: bool,
    armed_decision: Option<(String, String)>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    loading: bool,
    load_task: Option<Task<()>>,
    stream_task: Option<Task<()>>,
    pending_engine: Option<gpui::Subscription>,
    playback_task: Option<Task<()>>,
    decision_task: Option<Task<()>>,
    task_detail: Option<Entity<TaskDetailPage>>,
    task_detail_event: Option<gpui::Subscription>,
    task_detail_split: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InspectorTab {
    Overview,
    Trace,
    Conversation,
    Receipts,
}

impl WorkflowStoryPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        Self::with_selected_run(state, None, None, cx)
    }

    pub(crate) fn with_dashboard(
        state: Entity<AppState>,
        dashboard: CompanyWorkflowDashboardProjection,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_selected_run(state, None, Some(dashboard), cx)
    }

    pub(crate) fn new_for_run(
        state: Entity<AppState>,
        run_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_selected_run(state, Some(run_id), None, cx)
    }

    fn with_selected_run(
        state: Entity<AppState>,
        selected_run_id: Option<String>,
        seed: Option<CompanyWorkflowDashboardProjection>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            state,
            dashboard: None,
            workspace_tasks: None,
            surfaces: Vec::new(),
            interactive_surfaces: Default::default(),
            surface_task: None,
            surface_workspace_task: None,
            selected_run_id,
            selected_frame_id: None,
            replay_event_seq: None,
            playing: false,
            playback_speed: 1,
            inspector_tab: InspectorTab::Overview,
            include_future_evidence: false,
            run_checks_open: false,
            armed_decision: None,
            error: None,
            status: None,
            loading: false,
            load_task: None,
            stream_task: None,
            pending_engine: None,
            playback_task: None,
            decision_task: None,
            task_detail: None,
            task_detail_event: None,
            task_detail_split: false,
        };
        if let Some(dashboard) = seed {
            page.apply_dashboard(dashboard);
        }
        // The watch sends its own first snapshot. Do not race it with a
        // second request that could replace a live result with an error.
        page.loading = page.dashboard.as_ref().is_none_or(|d| d.stale);
        page.start_stream(cx);
        page
    }

    pub(crate) fn set_workspace_tasks(
        &mut self,
        company_id: String,
        tasks: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let next = Some((company_id, tasks));
        if self.workspace_tasks != next {
            self.workspace_tasks = next;
            cx.notify();
        }
    }

    fn task_links(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dashboard = self.dashboard.as_ref()?;
        let (company_id, tasks) = self.workspace_tasks.as_ref()?;
        if company_id != &dashboard.company_id || dashboard.stale {
            return None;
        }
        let mut seen = dashboard
            .runs
            .iter()
            .filter_map(|run| run.task_id.as_deref())
            .collect::<std::collections::HashSet<_>>();
        let mut links = Vec::new();
        for (id, title) in tasks {
            if id.trim().is_empty() || title.trim().is_empty() || !seen.insert(id.as_str()) {
                continue;
            }
            let id = id.clone();
            let key_id = id.clone();
            let selector = format!("workflow-task-{}", links.len());
            links.push(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .role(gpui::Role::Button)
                    .aria_label(format!("Open task {title}"))
                    .tab_index(0)
                    .cursor_pointer()
                    .px(px(10.))
                    .py(px(10.))
                    .rounded(px(6.))
                    .text_size(px(13.))
                    .text_color(theme.text)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .hover(|s| s.bg(theme.accent.opacity(0.09)))
                    .focus_visible(|s| s.border_1().border_color(theme.accent))
                    .on_click(cx.listener(move |page, _, _, cx| page.open_task(id.clone(), cx)))
                    .on_key_down(cx.listener(move |page, e: &gpui::KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            page.open_task(key_id.clone(), cx);
                        }
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                    .child(div().flex_none().text_color(theme.text_muted).child("→")),
            );
            if links.len() == 3 {
                break;
            }
        }
        (!links.is_empty()).then(|| {
            div()
                .mt(px(14.))
                .rounded(px(10.))
                .bg(theme.surface)
                .p(px(5.))
                .child(
                    div()
                        .p(px(10.))
                        .text_size(px(12.))
                        .text_color(theme.text_muted)
                        .child("Workspace tasks"),
                )
                .children(links)
                .into_any_element()
        })
    }

    fn open_task(&mut self, task_id: String, cx: &mut Context<Self>) {
        self.open_task_with_layout(task_id, false, cx);
    }

    fn split_task(&mut self, task_id: String, cx: &mut Context<Self>) {
        self.open_task_with_layout(task_id, true, cx);
    }

    fn open_task_with_layout(&mut self, task_id: String, split: bool, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let detail = cx
            .new(|cx| TaskDetailPage::new(state, task_id, cx).with_back_label("Back to workflow"));
        self.task_detail_event = Some(cx.subscribe(&detail, |this, _, event, cx| match event {
            TaskDetailEvent::Back => {
                this.task_detail = None;
                this.task_detail_split = false;
                cx.notify();
            }
            TaskDetailEvent::OpenRun(run_id) => {
                this.task_detail = None;
                this.task_detail_split = false;
                this.select_run(run_id.clone(), cx);
                cx.notify();
            }
        }));
        self.task_detail = Some(detail);
        self.task_detail_split = split;
        cx.notify();
    }

    pub(super) fn activate_surface_workspace_request(
        &mut self,
        surface_id: String,
        node_key: String,
        idempotency_key: String,
        cx: &mut Context<Self>,
    ) {
        if self.surface_workspace_task.is_some() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error =
                Some("Company OS is not connected. The workspace request was not opened.".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.status = Some("Verifying the linked workspace request…".into());
        self.surface_workspace_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::ACTIVATE_COMPANY_SURFACE_WORKSPACE_REQUEST,
                    serde_json::json!({
                        "surfaceId": surface_id,
                        "nodeKey": node_key,
                        "idempotencyKey": idempotency_key,
                    }),
                )
                .await;
            let _ = this.update(cx, |page, cx| {
                page.surface_workspace_task = None;
                match result {
                    Ok(value) => {
                        let operation = value.get("operation").and_then(Value::as_str);
                        let resource_kind = value.get("resourceKind").and_then(Value::as_str);
                        let resource_id = value
                            .get("resourceId")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        match (operation, resource_kind, resource_id) {
                            (Some("open"), Some("task"), Some(task_id)) => {
                                page.status =
                                    Some("Opened the linked task from its Surface request.".into());
                                page.open_task(task_id, cx);
                            }
                            (Some("split"), Some("task"), Some(task_id)) => {
                                page.status =
                                    Some("Opened the linked task beside the run review.".into());
                                page.split_task(task_id, cx);
                            }
                            (Some("open"), Some("run"), Some(run_id)) => {
                                page.status =
                                    Some("Opened the linked run from its Surface request.".into());
                                page.select_run(run_id, cx);
                            }
                            _ => {
                                page.error = Some(
                                    "Company OS returned an invalid workspace operation.".into(),
                                );
                                page.status = None;
                            }
                        }
                    }
                    Err(error) => {
                        page.error =
                            Some(format!("Workspace request was not opened: {error}").into());
                        page.status = None;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn start_stream(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.mark_reconnecting();
            self.pending_engine = Some(cx.observe(&self.state, |page, state, cx| {
                if state.read(cx).engine().is_some() {
                    page.pending_engine = None;
                    page.start_stream(cx);
                }
            }));
            return;
        };
        let selected_run_id = self.selected_run_id.clone();
        self.stream_task = Some(cx.spawn(async move |this, cx| {
            const RETRY_DELAY: Duration = Duration::from_secs(2);
            loop {
                let mut rx = match engine
                    .client()
                    .subscribe_checked(
                        methods::WATCH_COMPANY_WORKFLOWS,
                        serde_json::json!({"selectedRunId": selected_run_id}),
                    )
                    .await
                {
                    Ok(rx) => rx,
                    Err(_error) => {
                        if this
                            .update(cx, |page, cx| {
                                page.mark_reconnecting();
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        cx.background_executor().timer(RETRY_DELAY).await;
                        continue;
                    }
                };
                while let Some(value) = rx.recv().await {
                    let Ok(dashboard) =
                        serde_json::from_value::<CompanyWorkflowDashboardProjection>(value)
                    else {
                        continue;
                    };
                    if this
                        .update(cx, |page, cx| {
                            let previous_selection = page.selected_run_id.clone();
                            let fresh = !dashboard.stale;
                            page.apply_dashboard(dashboard);
                            if fresh {
                                page.loading = false;
                                page.load_task = None;
                                if page.surface_task.is_none() {
                                    page.load_surfaces(cx);
                                }
                            }
                            if previous_selection != page.selected_run_id {
                                page.start_stream(cx);
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                if this
                    .update(cx, |page, cx| {
                        page.mark_reconnecting();
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(RETRY_DELAY).await;
            }
        }));
    }

    fn mark_reconnecting(&mut self) {
        self.loading = false;
        if let Some(dashboard) = self.dashboard.as_mut() {
            dashboard.stale = true;
            self.status = Some(workflow_reconnecting_message(true).into());
        }
        self.armed_decision = None;
    }

    fn apply_dashboard(&mut self, dashboard: CompanyWorkflowDashboardProjection) {
        // The first failed poll produces a stale, empty placeholder. It does
        // not mean the company has no runs, and cannot replace a warm list.
        if dashboard.stale && dashboard.runs.is_empty() && dashboard.selected_story.is_none() {
            self.mark_reconnecting();
            return;
        }
        // A previous subscription may finish after the operator selects another run.
        // Keep the details and approval controls bound to the requested run.
        if let (Some(selected), Some(story)) = (
            self.selected_run_id.as_deref(),
            dashboard.selected_story.as_ref(),
        ) && selected != story.run.run_id
        {
            return;
        }
        if let Some((approval_id, _)) = self.armed_decision.as_ref() {
            let previous = self.story().and_then(|story| {
                story
                    .decisions
                    .iter()
                    .find(|item| &item.approval_id == approval_id)
            });
            let current = dashboard.selected_story.as_ref().and_then(|story| {
                story
                    .decisions
                    .iter()
                    .find(|item| &item.approval_id == approval_id)
            });
            if previous != current {
                self.armed_decision = None;
            }
        }
        let prior_revision = self.dashboard.as_ref().map(|value| value.revision);
        let gap = dashboard.base_revision.is_some() && dashboard.base_revision != prior_revision;
        let selected_story = dashboard.selected_story.as_ref();
        if self.selected_run_id.is_none() {
            self.selected_run_id = selected_story
                .map(|story| story.run.run_id.clone())
                .or_else(|| dashboard.runs.first().map(|run| run.run_id.clone()));
        }
        if self.selected_frame_id.as_deref().is_none_or(|frame_id| {
            selected_story
                .is_none_or(|story| !story.frames.iter().any(|frame| frame.frame_id == frame_id))
        }) {
            self.selected_frame_id = selected_story
                .and_then(active_frame)
                .map(|frame| frame.frame_id.clone());
        }
        self.status = if dashboard.stale {
            Some("Showing the last received records while Company OS reconnects. Decisions are unavailable until the connection is current.".into())
        } else if gap {
            Some("The run details were refreshed after an interruption in live updates.".into())
        } else {
            None
        };
        self.dashboard = Some(dashboard);
        self.error = None;
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.start_stream(cx);
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        let selected_run_id = self.selected_run_id.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::READ_COMPANY_WORKFLOWS,
                    serde_json::json!({ "selectedRunId": selected_run_id }),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<CompanyWorkflowDashboardProjection>(value)
                        .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                });
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(dashboard) => {
                        let previous_selection = page.selected_run_id.clone();
                        page.apply_dashboard(dashboard);
                        page.load_surfaces(cx);
                        if previous_selection != page.selected_run_id {
                            page.start_stream(cx);
                        }
                    }
                    Err(_error) => {
                        if let Some(dashboard) = page.dashboard.as_mut() {
                            dashboard.stale = true;
                        }
                        page.error =
                            Some(workflow_load_failure_message(page.dashboard.is_some()).into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_surfaces(&mut self, cx: &mut Context<Self>) {
        if std::env::var("HSM_COMPANY_SURFACES").as_deref() != Ok("1") {
            return;
        }
        let Some(run_id) = self.selected_run_id.clone() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.surface_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let result = engine
                    .client()
                    .call(
                        methods::READ_COMPANY_RUN_SURFACES,
                        serde_json::json!({"runId":run_id}),
                    )
                    .await;
                let keep = this
                    .update(cx, |page, cx| {
                        if page.selected_run_id.as_deref() != Some(run_id.as_str()) {
                            return false;
                        }
                        if let Ok(Value::Array(items)) = result {
                            page.surfaces = items;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(10))
                    .await;
            }
        }));
    }

    fn select_run(&mut self, run_id: String, cx: &mut Context<Self>) {
        if self.selected_run_id.as_deref() == Some(run_id.as_str()) {
            return;
        }
        self.selected_run_id = Some(run_id);
        // A brief opened for the previous run must not appear beside this run.
        self.task_detail = None;
        self.task_detail_event = None;
        self.task_detail_split = false;
        self.surfaces.clear();
        self.surface_task = None;
        self.selected_frame_id = None;
        self.replay_event_seq = None;
        self.armed_decision = None;
        self.playing = false;
        self.playback_task = None;
        self.include_future_evidence = false;
        self.inspector_tab = InspectorTab::Overview;
        self.run_checks_open = false;
        self.load_task = None;
        self.loading = true;
        self.error = None;
        self.start_stream(cx);
        cx.notify();
    }

    fn step_replay(&mut self, direction: i64, cx: &mut Context<Self>) {
        let Some(story) = self.story() else {
            return;
        };
        if story.events.is_empty() {
            return;
        }
        let current = self.replay_event_seq.unwrap_or(story.replay_max_event_seq);
        let index = story
            .events
            .iter()
            .position(|event| event.event_seq >= current)
            .unwrap_or(story.events.len() - 1);
        let next = (index as i64 + direction).clamp(0, story.events.len() as i64 - 1) as usize;
        self.replay_event_seq = Some(story.events[next].event_seq);
        self.armed_decision = None;
        cx.notify();
    }

    fn follow_live(&mut self, cx: &mut Context<Self>) {
        self.replay_event_seq = None;
        self.playing = false;
        self.playback_task = None;
        self.include_future_evidence = false;
        cx.notify();
    }

    fn replay_home(&mut self, cx: &mut Context<Self>) {
        self.replay_event_seq = self
            .story()
            .and_then(|story| story.events.first())
            .map(|event| event.event_seq);
        self.playing = false;
        self.playback_task = None;
        self.armed_decision = None;
        cx.notify();
    }

    fn cycle_playback_speed(&mut self, cx: &mut Context<Self>) {
        self.playback_speed = match self.playback_speed {
            1 => 2,
            2 => 5,
            5 => 10,
            _ => 1,
        };
        cx.notify();
    }

    fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        if self.story().is_none_or(|story| story.events.is_empty()) {
            return;
        }
        self.playing = !self.playing;
        if self.playing {
            self.armed_decision = None;
            if self.replay_event_seq.is_none()
                || self.replay_event_seq == self.story().map(|story| story.replay_max_event_seq)
            {
                self.replay_event_seq = self
                    .story()
                    .and_then(|story| story.events.first())
                    .map(|event| event.event_seq);
            }
            self.start_playback(cx);
        } else {
            self.playback_task = None;
        }
        cx.notify();
    }

    fn start_playback(&mut self, cx: &mut Context<Self>) {
        self.playback_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let delay = match this.update(cx, |page, cx| {
                    let delay = page.next_playback_delay();
                    if delay.is_none() && page.playing {
                        page.playing = false;
                        cx.notify();
                    }
                    delay
                }) {
                    Ok(Some(delay)) => delay,
                    _ => return,
                };
                cx.background_executor().timer(delay).await;
                if this
                    .update(cx, |page, cx| {
                        if !page.playing {
                            return;
                        }
                        let before = page.replay_event_seq;
                        page.step_replay(1, cx);
                        if page.replay_event_seq == before
                            || page.replay_event_seq
                                == page.story().map(|story| story.replay_max_event_seq)
                        {
                            page.playing = false;
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn next_playback_delay(&self) -> Option<Duration> {
        if !self.playing {
            return None;
        }
        let story = self.story()?;
        let current = self.replay_event_seq?;
        let index = story
            .events
            .iter()
            .position(|event| event.event_seq >= current)?;
        let next = story.events.get(index + 1)?;
        let current_time =
            chrono::DateTime::parse_from_rfc3339(&story.events[index].timestamp).ok();
        let next_time = chrono::DateTime::parse_from_rfc3339(&next.timestamp).ok();
        let millis = match (current_time, next_time) {
            (Some(current), Some(next)) => (next - current).num_milliseconds().max(100) as u64,
            _ => 800,
        } / u64::from(self.playback_speed.max(1));
        Some(Duration::from_millis(millis.clamp(80, 5_000)))
    }

    fn decide(&mut self, approval_id: String, decision: String, cx: &mut Context<Self>) {
        if let Some(reason) = self.decision_unavailable_reason() {
            self.armed_decision = None;
            self.error = Some(reason.into());
            cx.notify();
            return;
        }
        if self.armed_decision.as_ref() != Some(&(approval_id.clone(), decision.clone())) {
            self.armed_decision = Some((approval_id, decision));
            self.status =
                Some("Confirm this approval decision below. Company OS will re-check your authority and the current request. Cancel confirmation only dismisses this choice; it does not cancel the run.".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.mark_reconnecting();
            self.error = Some("Decision not sent. Wait for live updates and try again.".into());
            cx.notify();
            return;
        };
        let Some(decision_projection) = self
            .story()
            .and_then(|story| {
                story
                    .decisions
                    .iter()
                    .find(|item| item.approval_id == approval_id)
            })
            .cloned()
        else {
            self.error = Some("This approval has changed or is no longer available. Refresh and review the current request.".into());
            cx.notify();
            return;
        };
        if !decision_projection.can_decide
            || decision_projection.status != "pending"
            || !decision_projection
                .choices
                .iter()
                .any(|choice| choice.id == decision)
        {
            self.armed_decision = None;
            self.error = Some(
                "This action is no longer available. Refresh and review the current approval."
                    .into(),
            );
            cx.notify();
            return;
        }
        let idempotency_key = format!(
            "zeron:{}:{}:{}",
            approval_id, decision, decision_projection.request_digest
        );
        let selected_run_id = self.selected_run_id.clone();
        self.status = Some("Submitting your decision. Company OS is rechecking permission and the approval request…".into());
        self.decision_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::DECIDE_COMPANY_WORKFLOW_APPROVAL,
                    serde_json::json!({
                        "approvalId": approval_id,
                        "decision": decision,
                        "selectedRunId": selected_run_id,
                        "requestDigest": decision_projection.request_digest,
                        "presentationDigest": decision_projection.presentation_digest,
                        "subjectDigest": decision_projection.subject_digest,
                        "presentationRevision": decision_projection.presentation_revision,
                        "sourceChannel": "company_os_desktop",
                        "idempotencyKey": idempotency_key,
                    }),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<CompanyWorkflowDashboardProjection>(value)
                        .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                });
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(dashboard) => {
                        page.apply_dashboard(dashboard);
                        page.armed_decision = None;
                        page.status = Some("Company OS recorded the workflow decision.".into());
                    }
                    Err(_error) => {
                        page.error = Some(workflow_decision_failure_message().into());
                        page.status = None;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn story(&self) -> Option<&CompanyWorkflowStoryProjection> {
        self.dashboard
            .as_ref()?
            .selected_story
            .as_ref()
            .filter(|story| self.selected_run_id.as_deref() == Some(story.run.run_id.as_str()))
    }

    fn decision_unavailable_reason(&self) -> Option<&'static str> {
        if self.replay_event_seq.is_some() {
            Some(
                "Replay is read-only. Choose Back to latest to review and decide the current approval.",
            )
        } else if self.loading
            || self
                .dashboard
                .as_ref()
                .is_none_or(|dashboard| dashboard.stale)
        {
            Some("Waiting for current records. Refresh after reconnecting to review this approval.")
        } else {
            None
        }
    }
}

impl Render for WorkflowStoryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(detail) = &self.task_detail
            && !self.task_detail_split
        {
            return detail.clone().into_any_element();
        }
        let theme = Theme::of(cx).clone();
        let paper = theme.bg;
        let surface = theme.surface_card;
        let wash = theme.surface;
        let ink = theme.text;
        let muted = theme.text_muted;
        let faint = theme.text_faint;
        let border = theme.border;
        let blue = theme.accent;
        let green = theme.success;
        let amber = theme.warning;
        let red = theme.danger;

        let width = f32::from(window.viewport_size().width);
        let wide = width >= 1500.0;
        let compact = width < 1020.0;
        let dashboard = self.dashboard.as_ref();
        let tasks = self.task_links(&theme, cx);
        if dashboard.is_none_or(|d| d.runs.is_empty() && d.selected_story.is_none()) {
            let pending = dashboard.is_none_or(|d| d.stale);
            let (heading, description) = if self.error.is_some() {
                (
                    "Couldn’t refresh activity",
                    "We’ll keep checking. You can try again now.",
                )
            } else if pending && !self.loading && self.pending_engine.is_none() {
                (
                    "Activity is taking longer to load",
                    "We’ll keep checking. You can also refresh now.",
                )
            } else if pending {
                (
                    "Checking recent activity…",
                    "Runs and approvals will appear here automatically.",
                )
            } else if tasks.is_some() {
                (
                    "Choose a task to review",
                    "Once an agent starts work, you can follow its progress here.",
                )
            } else {
                (
                    "No runs yet",
                    "Start a task in Chat to follow its progress and review approvals here.",
                )
            };
            return div()
                .id("company-os-workflows")
                .size_full()
                .overflow_y_scroll()
                .bg(paper)
                .pt(px(Theme::TITLEBAR_HEIGHT + 32.))
                .px(px(if compact { 18. } else { 36. }))
                .child(
                    div()
                        .max_w(px(820.))
                        .mx_auto()
                        .child(div().text_size(px(26.)).text_color(ink).child("Workflows"))
                        .child(
                            div()
                                .mt(px(24.))
                                .text_size(px(16.))
                                .text_color(ink)
                                .debug_selector(move || {
                                    if pending {
                                        "workflow-pending"
                                    } else {
                                        "workflow-empty"
                                    }
                                    .into()
                                })
                                .child(heading),
                        )
                        .child(
                            div()
                                .mt(px(6.))
                                .text_size(px(13.))
                                .text_color(muted)
                                .child(description),
                        )
                        .when_some(tasks, |el, tasks| el.child(div().mt(px(16.)).child(tasks)))
                        .when(self.error.is_some() || !self.loading, |el| {
                            el.child(div().mt(px(18.)).flex().child(replay_button(
                                "workflow-refresh",
                                "Refresh",
                                cx.listener(|page, _, _, cx| page.load(cx)),
                                wash,
                                ink,
                            )))
                        }),
                )
                .into_any_element();
        }
        let ids: Vec<String> = self
            .surfaces
            .iter()
            .take(20)
            .filter(|item| {
                item.pointer("/content/kind").and_then(Value::as_str) == Some("openui_interactive")
            })
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        self.interactive_surfaces.retain(|id, _| ids.contains(id));
        for id in ids {
            if !self.interactive_surfaces.contains_key(&id) {
                let state = self.state.clone();
                let host = cx.new(|cx| {
                    crate::openui_host::OpenUIHost::new_surface(id.clone(), state, window, cx)
                });
                self.interactive_surfaces.insert(id, host);
            }
        }
        for item in &self.surfaces {
            if let (Some(id), Some(revision)) = (item["id"].as_str(), item["revision"].as_u64()) {
                if let Some(host) = self.interactive_surfaces.get(id) {
                    host.update(cx, |host, cx| host.observe_surface_revision(revision, cx));
                }
            }
        }
        let surfaces = self.surfaces.clone();
        let story = self.story();
        let replay_seq = self.replay_event_seq;
        let has_events = story.as_ref().is_some_and(|story| !story.events.is_empty());
        let stale = dashboard.as_ref().is_some_and(|dashboard| dashboard.stale);
        let decision_unavailable = self.decision_unavailable_reason();

        let run_rows: Vec<AnyElement> = dashboard
            .as_ref()
            .map(|dashboard| {
                dashboard
                    .runs
                    .iter()
                    .map(|run| {
                        let run_id = run.run_id.clone();
                        let key_id = run_id.clone();
                        let selected = self.selected_run_id.as_deref() == Some(run.run_id.as_str());
                        let tone = status_tone(&run.status, green, amber, red, blue, faint);
                        div()
                            .id(SharedString::from(format!("workflow-run-{}", run.run_id)))
                            .role(gpui::Role::Button)
                            .aria_label(format!(
                                "{} · {}",
                                run_title(run),
                                readable_label(&run.status)
                            ))
                            .tab_index(0)
                            .focus_visible(|style| style.border_1().border_color(blue))
                            .on_key_down(cx.listener(move |this, e: &gpui::KeyDownEvent, _, cx| {
                                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    this.select_run(key_id.clone(), cx);
                                }
                            }))
                            .px(px(14.0))
                            .py(px(13.0))
                            .border_b_1()
                            .border_color(border)
                            .bg(if selected { wash } else { surface })
                            .cursor_pointer()
                            .hover(|style| style.bg(wash))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_run(run_id.clone(), cx)
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .mt(px(6.0))
                                            .size(px(7.0))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(tone),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(13.0))
                                            .line_height(px(18.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(ink)
                                            .child(SharedString::from(run_title(run))),
                                    ),
                            )
                            .child(
                                div()
                                    .mt(px(7.0))
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .text_size(px(12.0))
                                    .text_color(tone)
                                    .child(SharedString::from(readable_label(&run.status)))
                                    .when(run.needs_human, |el| {
                                        el.child(div().text_color(amber).child("Needs attention"))
                                    }),
                            )
                            .child(
                                div()
                                    .mt(px(4.0))
                                    .text_size(px(13.0))
                                    .text_color(muted)
                                    .child(SharedString::from(display_time(&run.started_at))),
                            )
                            .child(
                                div()
                                    .mt(px(3.0))
                                    .text_size(px(13.0))
                                    .text_color(muted)
                                    .child(SharedString::from(display_provider(run))),
                            )
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let selected_run = dashboard.and_then(|d| {
            d.runs
                .iter()
                .find(|run| Some(run.run_id.as_str()) == self.selected_run_id.as_deref())
        });
        let graph = story.as_ref().map(|story| render_graph(
            story, self.selected_frame_id.as_deref(), replay_seq,
            surface, wash, ink, muted, faint, border, blue, green, amber, red, cx,
        )).unwrap_or_else(|| empty_panel(
            if self.loading { "Loading the selected run…" }
            else { "Select a run from Recent runs to review its progress and available records." },
            muted, wash, border,
        ));
        let inspector = story.as_ref().map(|story| render_inspector(
            story, self.selected_frame_id.as_deref(), replay_seq,
            self.armed_decision.as_ref(), decision_unavailable, self.inspector_tab,
            self.include_future_evidence, surface, wash, ink, muted, faint,
            border, green, amber, red, cx,
        )).unwrap_or_else(|| empty_panel(
            "Run details will appear here. If a selected run does not load, choose Refresh.",
            muted, wash, border,
        ));
        let decision = story
            .as_ref()
            .and_then(|story| {
                story
                    .decisions
                    .iter()
                    .find(|decision| decision.status == "pending")
            })
            .cloned();
        let mode_label = if let Some(seq) = replay_seq {
            format!("Replay · event {seq}")
        } else if stale {
            "Offline · last received records".into()
        } else if story.as_ref().is_some_and(|story| story.run.terminal) {
            "Latest · finished run".into()
        } else if story.is_some() {
            "Live · following updates".into()
        } else {
            "Run history".into()
        };
        let has_step_map = story
            .as_ref()
            .is_none_or(|story| !story.nodes.is_empty() || !story.branches.is_empty());

        let catalog = div().id("workflow-run-catalog")
            .when(compact, |el| el.w_full().h(px(220.0)))
            .when(!compact, |el| el.w(px(250.0)).h(px(640.0)).flex_none())
            .overflow_y_scroll().rounded(px(12.0)).border_1().border_color(border)
            .child(div().p(px(14.0)).text_size(px(14.0)).font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink).child(SharedString::from(format!("Recent runs ({})", run_rows.len()))))
            .children(if run_rows.is_empty() {
                vec![empty_row(
                    if self.loading { "Loading recent company work…" }
                    else if self.error.is_some() { "Run history is unavailable. Check the connection and choose Refresh." }
                    else { "No runs are available for this company. Start company work in Chat, then return here to review the recorded run." },
                    muted,
                )]
            } else { run_rows });

        // At normal desktop widths the details sit below the workflow, keeping both readable.
        let workspace = if story.is_none()
            && let Some(run) = selected_run
        {
            div()
                .flex_1()
                .min_w_0()
                .when(compact, |el| el.flex_none().w_full())
                .p(px(18.))
                .child(div().text_size(px(18.)).line_height(px(24.)).text_color(ink)
                    .child(run_title(run)))
                .child(label_value("Status", &readable_label(&run.status), ink, muted))
                .child(label_value("Agent", &display_provider(run), ink, muted))
                .child(label_value("Started", &display_time(&run.started_at), ink, muted))
                .when_some(run.finished_at.as_deref(), |el, time| {
                    el.child(label_value("Finished", &display_time(time), ink, muted))
                })
                .when_some(run.task_id.clone(), |el, id| {
                    el.child(div().mt(px(18.)).flex().child(replay_button(
                        "workflow-summary-task", "Open task",
                        cx.listener(move |this, _, _, cx| this.open_task(id.clone(), cx)), wash, ink,
                    )))
                })
                .child(div().mt(px(18.)).text_size(px(13.)).line_height(px(19.)).text_color(muted)
                    .child(if self.loading { "Checking run details…" } else {
                        "Only the run summary is available. Replay and approvals need the full record."
                    }))
        } else {
            div()
                .flex_1()
                .when(compact, |el| el.flex_none().w_full())
                .min_w_0()
                .flex()
                .gap(px(14.0))
                .when(!wide, |el| el.flex_col())
                .child(
                    div()
                        .min_w_0()
                        .when(wide || has_step_map, |el| {
                            el.h(px(if wide { 640.0 } else { 380.0 }))
                        })
                        .when(wide, |el| el.flex_1())
                        .when(!wide, |el| el.w_full().flex_none())
                        .child(graph),
                )
                .child(
                    div()
                        .min_w_0()
                        .h(px(if wide { 640.0 } else { 480.0 }))
                        .when(wide, |el| el.w(px(340.0)).flex_none())
                        .when(!wide, |el| el.w_full().flex_none())
                        .child(inspector),
                )
        };

        let workflow_content = div().id("company-os-workflows").size_full().overflow_y_scroll().bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 18.0)).pb(px(28.0))
            .px(px(if compact { 12.0 } else { 22.0 }))
            .child(div().max_w(px(1440.0)).mx_auto()
                .p(px(if compact { 16.0 } else { 22.0 }))
                .rounded(px(20.0)).bg(surface).border_1().border_color(border)
                .child(div().flex().flex_wrap().items_center().justify_between().gap(px(12.0))
                    .child(div().text_size(px(28.0)).font_weight(gpui::FontWeight::LIGHT)
                        .text_color(ink).child("Workflows"))
                    .child(replay_button("workflow-refresh",
                        if self.loading { "Refreshing…" } else { "Refresh" },
                        cx.listener(|this, _, _, cx| this.load(cx)), wash, ink)))
                .children(tasks)
                .when_some(story.as_ref(), |el, story| el.child(div().mt(px(18.0)).text_size(px(20.0)).line_height(px(26.0))
                    .font_weight(gpui::FontWeight::MEDIUM).text_color(ink)
                    .child(SharedString::from(run_title(&story.run)))))
                .when_some(story.as_ref(), |el, story| el.child(
                    div().mt(px(5.0)).text_size(px(12.0)).text_color(muted)
                        .child(SharedString::from(format!("{} · {} · {}",
                            readable_label(&story.run.status), display_provider(&story.run),
                            display_time(&story.run.started_at))))))
                .when(replay_seq.is_none(), |el| el.when_some(story.as_ref(), |el, story| {
                    el.child(render_run_result(story, ink, muted, red))
                        .child(render_review_context(story, ink, muted, wash, cx))
                }))
                .when(replay_seq.is_none() && !surfaces.is_empty(), |el| {
                    el.child(render_surfaces(&surfaces, &self.interactive_surfaces, surface, wash, ink, muted, border, cx))
                })
                .child(div().mt(px(14.0)).flex().flex_wrap().items_center().gap(px(8.0))
                    .when(story.is_some() || stale, |el| el.child(div().px(px(10.0)).py(px(7.0)).rounded(px(7.0))
                        .bg(if stale || replay_seq.is_some() { amber.opacity(0.09) } else { blue.opacity(0.08) })
                        .text_size(px(12.0)).text_color(if stale || replay_seq.is_some() { amber } else { blue })
                        .child(SharedString::from(mode_label))))
                    .when(has_events, |el| el
                        .child(replay_button("workflow-replay-home", "Start of replay",
                            cx.listener(|this, _, _, cx| this.replay_home(cx)), wash, ink))
                        .child(replay_button("workflow-replay-previous", "Previous",
                            cx.listener(|this, _, _, cx| { this.playing = false; this.step_replay(-1, cx); }), wash, ink))
                        .child(replay_button("workflow-replay-play",
                            if self.playing { "Pause replay" } else { "Play replay" },
                            cx.listener(|this, _, _, cx| this.toggle_playback(cx)), wash, ink))
                        .child(replay_button("workflow-replay-next", "Next",
                            cx.listener(|this, _, _, cx| { this.playing = false; this.step_replay(1, cx); }), wash, ink))
                        .child(replay_button("workflow-replay-speed", format!("Speed {}×", self.playback_speed),
                            cx.listener(|this, _, _, cx| this.cycle_playback_speed(cx)), wash, ink)))
                    .when(replay_seq.is_some(), |el| el.child(replay_button("workflow-replay-live", "Back to latest",
                        cx.listener(|this, _, _, cx| this.follow_live(cx)), blue.opacity(0.09), blue))))
                .when(replay_seq.is_some(), |el| el.child(
                    div().mt(px(7.0)).text_size(px(12.0)).line_height(px(18.0)).text_color(muted)
                        .child("Replay shows recorded events; it does not rerun work. Run status and checks show the latest received state.")))
                .when_some(self.error.clone(), |el, error| el.child(message_strip(error, red, red.opacity(0.08))))
                .when_some(self.status.clone(), |el, status| el.child(message_strip(status, blue, blue.opacity(0.08))))
                .when_some(decision, |el, decision| el.child(render_decision_banner(
                    decision, self.armed_decision.as_ref(), decision_unavailable,
                    amber, red, green, ink, muted, border, cx,
                )))
                .when_some(story.as_ref(), |el, story| el.child(render_run_checks(
                    story, self.run_checks_open, surface, wash, ink, muted, border, green, amber, red, blue, cx,
                )))
                .child(div().mt(px(16.0)).flex().gap(px(14.0))
                    .when(compact, |el| el.flex_col())
                    .child(catalog)
                    .child(workspace)))
            .into_any_element();
        if self.task_detail_split {
            if let Some(detail) = &self.task_detail {
                return div()
                    .id("company-os-workflow-surface-split")
                    .size_full()
                    .flex()
                    .when(compact, |el| el.flex_col().overflow_y_scroll())
                    .gap(px(12.0))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .when(compact, |el| el.w_full().h(px(640.0)).flex_none())
                            .child(workflow_content),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .w(px(440.0))
                            .flex_none()
                            .h_full()
                            .when(compact, |el| el.w_full().h(px(640.0)))
                            .child(detail.clone()),
                    )
                    .into_any_element();
            }
        }
        workflow_content
    }
}

#[allow(clippy::too_many_arguments)]
fn render_run_checks(
    story: &CompanyWorkflowStoryProjection,
    open: bool,
    surface: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    blue: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let unavailable = story.trust.execution_integrity.state == "unknown"
        && matches!(
            story.trust.outcome_quality.state.as_str(),
            "unknown" | "not_evaluated"
        );
    let review_needed = [
        &story.trust.execution_integrity,
        &story.trust.outcome_quality,
    ]
    .iter()
    .any(|axis| matches!(axis.state.as_str(), "fail" | "needs_review"));
    div()
        .id("workflow-run-checks")
        .mt(px(12.0))
        .child(
            div()
                .id("workflow-run-checks-toggle")
                .role(gpui::Role::Button)
                .aria_label(if open {
                    "Collapse Run checks"
                } else {
                    "Expand Run checks"
                })
                .tab_index(0)
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .py(px(8.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .hover(|style| style.bg(wash))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.run_checks_open = !this.run_checks_open;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        this.run_checks_open = !this.run_checks_open;
                        cx.notify();
                    }
                }))
                .text_size(px(13.0))
                .text_color(ink)
                .child(if open {
                    "⌄ Run checks"
                } else {
                    "› Run checks"
                })
                .when(
                    !open && (unavailable || review_needed || story.degraded),
                    |el| {
                        el.child(div().text_size(px(12.0)).text_color(muted).child(
                            if review_needed {
                                "Review needed"
                            } else if unavailable {
                                "Checks unavailable"
                            } else {
                                "Some records unavailable"
                            },
                        ))
                    },
                ),
        )
        .when(open, |el| {
            el.child(render_trust_verdict(
                story, surface, wash, ink, muted, border, green, amber, red, blue,
            ))
            .when(story.degraded, |el| {
                el.child(label_value(
                    "Record availability",
                    "Some records were not supplied. Refresh to check for updates.",
                    muted,
                    muted,
                ))
                .when(!story.degraded_reasons.is_empty(), |el| {
                    el.child(label_value(
                        "Details",
                        &story
                            .degraded_reasons
                            .iter()
                            .map(|reason| readable_label(reason))
                            .collect::<Vec<_>>()
                            .join(" · "),
                        muted,
                        muted,
                    ))
                })
            })
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_trust_verdict(
    story: &CompanyWorkflowStoryProjection,
    surface: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    blue: gpui::Hsla,
) -> AnyElement {
    div()
        .id("workflow-two-part-trust-verdict")
        .mt(px(12.0))
        .p(px(12.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(border)
        .bg(wash)
        .child(
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child("Latest received checks"),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(px(12.0))
                        .text_color(muted)
                        .child(SharedString::from(story.trust.recommendation.clone())),
                ),
        )
        .child(
            div()
                .mt(px(8.0))
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(trust_axis_card(
                    "Execution checks",
                    &story.trust.execution_integrity,
                    surface,
                    ink,
                    muted,
                    border,
                    green,
                    amber,
                    red,
                    blue,
                ))
                .child(trust_axis_card(
                    "Result quality",
                    &story.trust.outcome_quality,
                    surface,
                    ink,
                    muted,
                    border,
                    green,
                    amber,
                    red,
                    blue,
                )),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn trust_axis_card(
    title: &'static str,
    axis: &WorkflowTrustAxisProjection,
    surface: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    blue: gpui::Hsla,
) -> AnyElement {
    let tone = match axis.state.as_str() {
        "pass" => green,
        "fail" => red,
        "needs_review" => amber,
        "not_evaluated" | "unknown" => blue,
        _ => muted,
    };
    div()
        .flex_1()
        .min_w(px(240.0))
        .p(px(9.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(border)
        .bg(surface)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(div().text_size(px(12.0)).text_color(muted).child(title))
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(tone.opacity(0.12))
                        .text_size(px(12.0))
                        .text_color(tone)
                        .child(check_label(&axis.state)),
                ),
        )
        .child(
            div()
                .mt(px(5.0))
                .text_size(px(12.0))
                .text_color(ink)
                .child(SharedString::from(axis.label.clone())),
        )
        .child(
            div()
                .mt(px(3.0))
                .text_size(px(12.0))
                .text_color(muted)
                .child(SharedString::from(format!(
                    "{} · {} evidence reference{}",
                    axis.reason_codes
                        .iter()
                        .map(|reason| readable_label(reason))
                        .collect::<Vec<_>>()
                        .join(" · "),
                    axis.evidence_refs.len(),
                    if axis.evidence_refs.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                ))),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_graph(
    story: &CompanyWorkflowStoryProjection,
    selected_frame_id: Option<&str>,
    replay_seq: Option<i64>,
    surface: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    faint: gpui::Hsla,
    border: gpui::Hsla,
    blue: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let layout = layout_workflow_graph(story);
    let mut rows: Vec<AnyElement> = story
        .nodes
        .iter()
        .map(|node| {
            let frame_id = node.latest_frame_id.clone();
            let selected = selected_frame_id == Some(frame_id.as_str());
            let status = node_status_at(node, replay_seq);
            let tone = status_tone(&status, green, amber, red, blue, faint);
            let lane = layout
                .placements
                .iter()
                .find(|placement| {
                    placement.item_kind == "frame" && placement.item_id == node.latest_frame_id
                })
                .map(|placement| placement.lane)
                .unwrap_or(node.depth.min(8));
            let offset = (lane.min(3) as f32) * 14.0;
            let meta = node_meta(node);
            div()
                .id(SharedString::from(format!(
                    "workflow-node-{}",
                    node.node_key
                )))
                .ml(px(offset))
                .mb(px(9.0))
                .flex()
                .items_stretch()
                .child(
                    div()
                        .w(px(18.0))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(div().w(px(1.0)).h(px(11.0)).bg(border))
                        .child(div().size(px(8.0)).rounded_full().bg(tone))
                        .child(div().w(px(1.0)).flex_1().bg(border)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "workflow-node-card-{}",
                            node.node_key
                        )))
                        .flex_1()
                        .min_w_0()
                        .px(px(13.0))
                        .py(px(11.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(if selected { tone } else { border })
                        .bg(if selected { wash } else { surface })
                        .cursor_pointer()
                        .hover(|style| style.bg(wash))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_frame_id = Some(frame_id.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(13.0))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(ink)
                                        .child(SharedString::from(readable_label(&node.node_id))),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(tone)
                                        .child(SharedString::from(readable_label(&status))),
                                ),
                        )
                        .child(
                            div()
                                .mt(px(5.0))
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .items_center()
                                .text_size(px(12.0))
                                .text_color(muted)
                                .child(SharedString::from(readable_label(&node.node_kind)))
                                .child(SharedString::from(meta)),
                        ),
                )
                .into_any_element()
        })
        .collect();
    for branch in story.branches.iter().filter(|branch| {
        replay_seq.is_none()
            || branch
                .fork_point_event_seq
                .is_none_or(|seq| seq <= replay_seq.unwrap_or(i64::MAX))
    }) {
        let offset = (branch.lane.min(3) as f32) * 14.0;
        let tone = if branch.winner { green } else { blue };
        rows.push(
            div()
                .id(SharedString::from(format!(
                    "workflow-branch-{}",
                    branch.branch_id
                )))
                .ml(px(offset))
                .mb(px(9.0))
                .flex()
                .items_center()
                .child(div().w(px(18.0)).h(px(1.0)).bg(tone.opacity(0.55)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(13.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(if branch.winner { tone } else { border })
                        .bg(if branch.winner {
                            tone.opacity(0.07)
                        } else {
                            surface
                        })
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_size(px(12.0))
                                .text_color(ink)
                                .child(SharedString::from(branch.label.clone()))
                                .child(SharedString::from(if branch.winner {
                                    "Selected path"
                                } else {
                                    "Alternative path"
                                })),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .text_size(px(12.0))
                                .text_color(muted)
                                .child(SharedString::from(format!(
                                    "Path {} · {}",
                                    branch.lane + 1,
                                    readable_label(&branch.state)
                                ))),
                        ),
                )
                .into_any_element(),
        );
    }
    div()
        .id("workflow-live-graph")
        .w_full()
        .when(!rows.is_empty(), |el| el.h_full())
        .overflow_y_scroll()
        .rounded(px(12.0))
        .border_1()
        .border_color(border)
        .bg(wash.opacity(0.45))
        .p(px(16.0))
        .child(
            div()
                .mb(px(13.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(if story.nodes.is_empty() {
                            "Run records"
                        } else if replay_seq.is_some() {
                            "Workflow steps · replay"
                        } else {
                            "Workflow steps"
                        }),
                )
                .when(!story.nodes.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(faint)
                            .child(SharedString::from(format!(
                                "{} steps · {} paths",
                                story.nodes.len(),
                                if story.nodes.is_empty() && story.branches.is_empty() {
                                    0
                                } else {
                                    layout.lane_count
                                }
                            ))),
                    )
                }),
        )
        .children(if rows.is_empty() {
            vec![render_run_fallback(story, replay_seq, ink, muted, wash, cx)]
        } else {
            rows
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_inspector(
    story: &CompanyWorkflowStoryProjection,
    selected_frame_id: Option<&str>,
    replay_seq: Option<i64>,
    armed_decision: Option<&(String, String)>,
    decision_unavailable: Option<&'static str>,
    inspector_tab: InspectorTab,
    include_future_evidence: bool,
    surface: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    faint: gpui::Hsla,
    border: gpui::Hsla,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    let frame = selected_frame_id
        .and_then(|id| story.frames.iter().find(|frame| frame.frame_id == id))
        .or_else(|| active_frame(story));
    let overview = cx.listener(|this, _, _, cx| {
        this.inspector_tab = InspectorTab::Overview;
        cx.notify();
    });
    let trace_tab = cx.listener(|this, _, _, cx| {
        this.inspector_tab = InspectorTab::Trace;
        cx.notify();
    });
    let conversation_tab = cx.listener(|this, _, _, cx| {
        this.inspector_tab = InspectorTab::Conversation;
        cx.notify();
    });
    let receipts_tab = cx.listener(|this, _, _, cx| {
        this.inspector_tab = InspectorTab::Receipts;
        cx.notify();
    });
    let spoiler = cx.listener(|this, _, _, cx| {
        this.include_future_evidence = !this.include_future_evidence;
        cx.notify();
    });
    let mut content = div()
        .id("workflow-node-inspector")
        .size_full()
        .overflow_y_scroll()
        .rounded(px(12.0))
        .border_1()
        .border_color(border)
        .bg(surface)
        .p(px(15.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child("Run details"),
        )
        .child(
            div()
                .mt(px(10.0))
                .flex()
                .flex_wrap()
                .gap(px(4.0))
                .child(inspector_tab_button(
                    "inspector-overview",
                    "Overview",
                    inspector_tab == InspectorTab::Overview,
                    overview,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-trace",
                    "Activity",
                    inspector_tab == InspectorTab::Trace,
                    trace_tab,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-conversation",
                    "Conversation",
                    inspector_tab == InspectorTab::Conversation,
                    conversation_tab,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-receipts",
                    "Receipts & approvals",
                    inspector_tab == InspectorTab::Receipts,
                    receipts_tab,
                    wash,
                    ink,
                    muted,
                )),
        );
    if inspector_tab != InspectorTab::Overview {
        let items = match inspector_tab {
            InspectorTab::Trace => &story.trace,
            InspectorTab::Conversation => &story.conversation,
            InspectorTab::Receipts => &story.receipts,
            InspectorTab::Overview => unreachable!(),
        };
        let visible = inspector_items_at(items, replay_seq, include_future_evidence);
        content = content.when(replay_seq.is_some(), |content| {
            content.child(
                div()
                    .id("inspector-spoiler")
                    .mt(px(9.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(if include_future_evidence {
                        amber.opacity(0.10)
                    } else {
                        wash
                    })
                    .cursor_pointer()
                    .on_click(spoiler)
                    .text_size(px(12.0))
                    .text_color(if include_future_evidence {
                        amber
                    } else {
                        muted
                    })
                    .child(if include_future_evidence {
                        "Showing all records · Limit to replay point"
                    } else {
                        "Showing records up to this point · Show all records"
                    }),
            )
        });
        content = content.child(div().mt(px(9.0)).text_size(px(12.0)).line_height(px(18.0)).text_color(muted).child(
            match inspector_tab {
                InspectorTab::Conversation => "Conversation records supplied by Company OS. Some records describe messages without including the message text.",
                InspectorTab::Trace => "Recorded execution activity. These events describe what ran; they do not establish the quality of the result.",
                _ => "Recorded receipts, references and approval details. References are identifiers; opening their source is not available on this screen.",
            }
        ));
        if replay_seq.is_some() && items.iter().any(|item| item.event_seq.is_none()) {
            content = content.child(empty_row(
                "Records without an event number have unknown replay timing.",
                muted,
            ));
        }
        if visible.is_empty() {
            content = content.child(empty_row(
                inspector_empty_message(
                    inspector_tab,
                    !items.is_empty(),
                    replay_seq,
                    include_future_evidence,
                ),
                muted,
            ));
        } else {
            for item in visible {
                content = content.child(
                    div()
                        .mt(px(8.0))
                        .p(px(9.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(border)
                        .child(label_value(
                            "Record",
                            &readable_label(&item.title),
                            ink,
                            muted,
                        ))
                        .child(label_value("Detail", &item.summary, ink, muted))
                        .when_some(item.event_seq, |el, seq| {
                            el.child(label_value("Event", &format!("#{seq}"), ink, muted))
                        })
                        .when_some(item.digest.clone(), |el, digest| {
                            el.child(label_value("Digest", &short_digest(&digest), ink, muted))
                        })
                        .when_some(item.timestamp.clone(), |el, timestamp| {
                            el.child(label_value("Time", &display_time(&timestamp), ink, muted))
                        }),
                );
            }
        }
        if inspector_tab == InspectorTab::Receipts {
            let references: Vec<_> = story
                .frames
                .iter()
                .flat_map(|frame| frame.evidence_refs.iter().chain(&frame.output_refs))
                .filter(|reference| {
                    include_future_evidence
                        || replay_seq.is_none()
                        || reference
                            .event_seq
                            .is_none_or(|seq| seq <= replay_seq.unwrap_or(i64::MAX))
                })
                .collect();
            if !references.is_empty() {
                content = content.child(section_title("Workflow evidence references", faint));
                for reference in references {
                    content = content.child(label_value(
                        &readable_label(&reference.kind),
                        &reference.id,
                        ink,
                        muted,
                    ));
                }
            }
            if let Some(decision) = story.decisions.first() {
                content = content
                    .child(section_title("Approval identity · latest state", faint))
                    .child(label_value("Approval", &decision.approval_id, ink, muted))
                    .child(label_value(
                        "Revision",
                        &decision.presentation_revision.to_string(),
                        ink,
                        muted,
                    ))
                    .child(label_value(
                        "Request",
                        &short_digest(&decision.request_digest),
                        ink,
                        muted,
                    ))
                    .child(label_value(
                        "Presentation",
                        &short_digest(&decision.presentation_digest),
                        ink,
                        muted,
                    ))
                    .child(label_value(
                        "Channels",
                        &decision.allowed_channels.join(", "),
                        ink,
                        muted,
                    ));
            }
        }
        return content.into_any_element();
    }
    if !story.controller.terminal
        && !matches!(
            story.controller.next_action.trim(),
            "" | "Observe run" | "Decide approval"
        )
    {
        content = content.child(label_value(
            "Next step · latest state",
            &readable_label(&story.controller.next_action),
            ink,
            muted,
        ));
    }
    if needs_recovery(&story.run.status) || story.controller.blocker.is_some() {
        content = content.child(section_title("Continue this work", faint));
        for action in story.controller.legal_actions.iter().filter(|action| {
            !matches!(action.action_id.as_str(), "decide_approval" | "observe_run")
        }) {
            content = content.child(label_value(
                "Company OS suggestion",
                &readable_label(&action.label),
                ink,
                muted,
            ));
        }
        content = content.child(empty_row(
            if story.run.task_id.is_some() {
                "Review the task instructions and owner before deciding the next step."
            } else {
                "Review Activity for the recorded cause, then continue the original conversation."
            },
            muted,
        ));
    }
    if let Some(task_id) = story.run.task_id.clone() {
        let key_task_id = task_id.clone();
        content = content.child(
            div()
                .id("workflow-open-task")
                .role(gpui::Role::Button)
                .aria_label("Open task details")
                .tab_index(0)
                .my(px(12.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(7.0))
                .bg(wash)
                .text_size(px(13.0))
                .text_color(ink)
                .cursor_pointer()
                .hover(|style| style.bg(ink.opacity(0.08)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_task(task_id.clone(), cx);
                }))
                .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        this.open_task(key_task_id.clone(), cx);
                    }
                }))
                .child("Open task details →"),
        );
    }
    if let Some(replay_seq) = replay_seq
        && let Some(event) = story
            .events
            .iter()
            .filter(|event| event.event_seq <= replay_seq)
            .max_by_key(|event| event.event_seq)
    {
        content = content
            .child(section_title("Selected replay event", faint))
            .child(label_value(
                "Event",
                &format!(
                    "#{} · {}",
                    event.event_seq,
                    readable_label(&event.event_type)
                ),
                ink,
                muted,
            ))
            .child(label_value(
                "Phase",
                &readable_label(&event.phase),
                ink,
                muted,
            ))
            .when_some(event.backend.clone(), |el, backend: String| {
                el.child(label_value(
                    "Agent runtime",
                    &runtime_label(&backend),
                    ink,
                    muted,
                ))
            })
            .when_some(event.model.clone(), |el, model: String| {
                el.child(label_value("Model", &model, ink, muted))
            })
            .when_some(event.tool_name.clone(), |el, tool: String| {
                el.child(label_value("Tool", &tool, ink, muted))
            })
            .when_some(event.error_code.clone(), |el, error: String| {
                el.child(label_value("Error", &error, red, muted))
            })
            .child(label_value(
                "Time",
                &display_time(&event.timestamp),
                ink,
                muted,
            ));
    }
    if let Some(frame) = frame {
        content = content
            .child(section_title("Selected step · latest state", faint))
            .child(label_value(
                "Step",
                &readable_label(&frame.node_id),
                ink,
                muted,
            ))
            .child(label_value(
                "Type",
                &readable_label(&frame.node_kind),
                ink,
                muted,
            ))
            .child(label_value(
                "Status",
                &readable_label(&frame.status),
                ink,
                muted,
            ))
            .child(label_value(
                "Attempt",
                &frame.attempt.to_string(),
                ink,
                muted,
            ))
            .when_some(frame.iteration_index, |el, iteration| {
                el.child(label_value("Iteration", &iteration.to_string(), ink, muted))
            })
            .when_some(frame.producer_actor.clone(), |el, actor: String| {
                el.child(label_value("Performed by", &actor, ink, muted))
            })
            .when_some(frame.reviewer_actor.clone(), |el, actor: String| {
                el.child(label_value("Reviewer", &actor, ink, muted))
            })
            .when_some(frame.wait.clone(), |el, wait| {
                el.child(section_title("Waiting for", faint))
                    .child(label_value(
                        "Condition",
                        &readable_label(&wait.predicate),
                        amber,
                        muted,
                    ))
                    .child(label_value(
                        "Checks so far",
                        &wait.evaluation_count.to_string(),
                        ink,
                        muted,
                    ))
                    .when_some(wait.next_evaluation_at.as_deref(), |el, time| {
                        el.child(label_value("Next check", &display_time(time), ink, muted))
                    })
                    .when_some(wait.deadline_at.as_deref(), |el, time| {
                        el.child(label_value("Deadline", &display_time(time), ink, muted))
                    })
            })
            .child(section_title("Step evidence", faint))
            .child(label_value(
                "References in Receipts & approvals",
                &(frame.evidence_refs.len() + frame.output_refs.len()).to_string(),
                ink,
                muted,
            ));
    }
    content = content
        .child(section_title("Usage and cost · whole run", faint))
        .child(label_value(
            "Tokens",
            &if story.economics.known {
                story.economics.total_tokens.to_string()
            } else {
                "Not reported".into()
            },
            ink,
            muted,
        ))
        .when_some(story.economics.cost_usd, |el, cost| {
            el.child(label_value("Cost", &format!("${cost:.4}"), green, muted))
        })
        .when(story.economics.cost_usd.is_none(), |el| {
            el.child(label_value("Cost", "Not reported", ink, muted))
        })
        .when(!story.economics.providers.is_empty(), |el| {
            el.child(label_value(
                "Providers",
                &story
                    .economics
                    .providers
                    .iter()
                    .map(|provider| runtime_label(provider))
                    .collect::<Vec<_>>()
                    .join(", "),
                ink,
                muted,
            ))
        })
        .when(!story.economics.models.is_empty(), |el| {
            el.child(label_value(
                "Models",
                &story.economics.models.join(", "),
                ink,
                muted,
            ))
        });
    if let Some(decision) = story
        .decisions
        .iter()
        .find(|decision| decision.status == "pending")
    {
        let decision = decision.clone();
        content = content
            .child(section_title("Current approval", faint))
            .child(label_value("Risk", &decision.risk_level, amber, muted))
            .child(label_value("Reason", &decision.policy_reason, ink, muted))
            .child(decision_envelope_summary(&decision, ink, muted, border))
            .child(decision_controls(
                decision,
                armed_decision,
                decision_unavailable,
                green,
                red,
                wash,
                ink,
                border,
                cx,
            ));
    }
    if let Some((decision, receipt)) = story
        .decisions
        .iter()
        .rev()
        .find_map(|decision| decision.receipt.as_ref().map(|receipt| (decision, receipt)))
    {
        content = content
            .child(section_title("Latest recorded decision", faint))
            .child(label_value(
                "Decision",
                &readable_label(&decision.status),
                if decision.status == "approved" {
                    green
                } else {
                    red
                },
                muted,
            ))
            .child(label_value("Decided by", &receipt.decided_by, ink, muted))
            .child(label_value(
                "Decided at",
                &display_time(&receipt.decided_at),
                ink,
                muted,
            ))
            .child(label_value(
                "Event sequence",
                &receipt.event_seq.to_string(),
                ink,
                muted,
            ))
            .child(label_value(
                "Source channel",
                &readable_label(&receipt.source_channel),
                ink,
                muted,
            ));
    }
    content = content
        .child(section_title("Run identity", faint))
        .child(label_value("Recorded title", &story.run.title, ink, muted))
        .child(label_value("Run", &story.run.run_id, ink, muted))
        .when_some(story.run.model.as_deref(), |el, model| {
            el.child(label_value("Model", model, ink, muted))
        })
        .child(label_value(
            "Started · local time",
            &display_time(&story.run.started_at),
            ink,
            muted,
        ))
        .when_some(story.run.finished_at.as_deref(), |el, time| {
            el.child(label_value(
                "Finished · local time",
                &display_time(time),
                ink,
                muted,
            ))
        })
        .when_some(story.run.task_id.as_deref(), |el, task| {
            el.child(label_value("Task reference", task, ink, muted))
        })
        .when_some(story.run.company_agent_id.as_deref(), |el, agent| {
            el.child(label_value("Agent reference", agent, ink, muted))
        });
    content.into_any_element()
}

fn render_decision_banner(
    decision: WorkflowDecisionProjection,
    armed: Option<&(String, String)>,
    unavailable: Option<&'static str>,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    green: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    div()
        .id("workflow-pending-approval")
        .mt(px(12.0))
        .p(px(12.0))
        .rounded(px(11.0))
        .border_1()
        .border_color(amber.opacity(0.45))
        .bg(amber.opacity(0.08))
        .flex()
        .flex_col()
        .items_start()
        .gap(px(12.0))
        .child(
            div()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(SharedString::from(format!(
                            "Approval needed · {} · {} risk",
                            readable_label(&decision.action_type),
                            decision.risk_level
                        ))),
                )
                .child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(12.0))
                        .text_color(muted)
                        .child(SharedString::from(decision.policy_reason.clone())),
                )
                .child(decision_envelope_summary(&decision, ink, muted, border)),
        )
        .child(decision_controls(
            decision,
            armed,
            unavailable,
            green,
            red,
            amber.opacity(0.1),
            ink,
            border,
            cx,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn decision_controls(
    decision: WorkflowDecisionProjection,
    armed: Option<&(String, String)>,
    unavailable: Option<&'static str>,
    green: gpui::Hsla,
    red: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    border: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    if let Some(reason) = unavailable {
        return empty_row(reason, ink);
    }
    let approve_choice = decision
        .choices
        .iter()
        .find(|choice| choice.id == "approved")
        .cloned();
    let reject_choice = decision
        .choices
        .iter()
        .find(|choice| choice.id == "rejected")
        .cloned();
    if !decision.can_decide || (approve_choice.is_none() && reject_choice.is_none()) {
        return div()
            .mt(px(8.0))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.0))
            .child(div().text_size(px(12.0)).text_color(red).child(
                "This approval cannot be decided here. Open the Company OS workspace in your browser to review it with authorized access, then return and Refresh. Opening the workspace does not submit a decision.",
            ))
            .child(
                decision_button("workflow-open-approval-workspace", "Open Company OS workspace", ink, wash, border)
                    .role(gpui::Role::Button)
                    .aria_label("Open Company OS workspace in browser to review approval")
                    .tab_index(0)
                    .on_click(cx.listener(|_, _, _, cx| cx.open_url("http://127.0.0.1:3050/workspace/start")))
                    .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            cx.open_url("http://127.0.0.1:3050/workspace/start");
                        }
                    })),
            )
            .into_any_element();
    }
    let approve_armed = armed == Some(&(decision.approval_id.clone(), "approved".to_owned()));
    let reject_armed = armed == Some(&(decision.approval_id.clone(), "rejected".to_owned()));
    let approval_id = decision.approval_id.clone();
    let rejection_id = decision.approval_id.clone();
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(div().w_full().text_size(px(12.0)).text_color(ink).child(
            "Approve or reject only the request shown above. Company OS verifies your authority and that the request is still current before recording the decision.",
        ))
        .when_some(approve_choice, |element, choice| {
            element.child(
                decision_button(
                    "workflow-approve",
                    if approve_armed {
                        format!("Confirm {}", choice.label)
                    } else {
                        choice.label
                    },
                    if approve_armed { green } else { ink },
                    wash,
                    border,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.decide(approval_id.clone(), "approved".into(), cx)
                })),
            )
        })
        .when_some(reject_choice, |element, choice| {
            element.child(
                decision_button(
                    "workflow-reject",
                    if reject_armed {
                        format!("Confirm {}", choice.label)
                    } else {
                        choice.label
                    },
                    red,
                    wash,
                    border,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.decide(rejection_id.clone(), "rejected".into(), cx)
                })),
            )
        })
        .when(approve_armed || reject_armed, |el| {
            el.child(
                decision_button(
                    "workflow-cancel-decision",
                    "Cancel confirmation",
                    ink,
                    wash,
                    border,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.armed_decision = None;
                    this.status = None;
                    cx.notify();
                })),
            )
        })
        .into_any_element()
}

fn active_frame(story: &CompanyWorkflowStoryProjection) -> Option<&WorkflowFrameProjection> {
    story
        .frames
        .iter()
        .find(|frame| matches!(frame.status.as_str(), "running" | "waiting" | "pending"))
        .or_else(|| story.frames.last())
}

fn node_meta(node: &WorkflowNodeProjection) -> String {
    let mut parts = vec![format!("#{:02}", node.node_order + 1)];
    if let Some(iteration) = node.iteration_index {
        parts.push(format!("iteration {iteration}"));
    }
    if node.frame_ids.len() > 1 {
        parts.push(format!("{} attempts", node.frame_ids.len()));
    }
    parts.join(" · ")
}

fn status_tone(
    status: &str,
    green: gpui::Hsla,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    blue: gpui::Hsla,
    faint: gpui::Hsla,
) -> gpui::Hsla {
    match status.to_ascii_lowercase().as_str() {
        "success" | "succeeded" | "completed" | "done" => green,
        "waiting"
        | "pending"
        | "paused"
        | "parked"
        | "needs_human"
        | "requires_human"
        | "needs_review"
        | "awaiting_approval"
        | "approval_required"
        | "waiting_for_approval" => amber,
        "error" | "failed" | "cancelled" | "canceled" | "timed_out" | "timeout" | "interrupted" => {
            red
        }
        "running" | "active" | "in_progress" => blue,
        _ => faint,
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[gpui::test]
    fn first_open_does_not_report_empty_history_before_attachment(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::default()));
        let (_, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| AppState::new());
            WorkflowStoryPage::new(state, cx)
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("workflow-pending").is_some());
        assert!(cx.debug_bounds("workflow-empty").is_none());
    }

    #[gpui::test]
    fn only_distinct_tasks_from_the_current_company_appear(cx: &mut gpui::TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        let (out, _requests) = tokio::sync::mpsc::channel(16);
        let (_replies, inbound) = tokio::sync::mpsc::channel(16);
        let engine =
            crate::state::EngineHandle::from_test_client(zeron_rpc::RpcClient::new(out, inbound));
        cx.update(|cx| cx.set_global(Theme::default()));
        let (page, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| {
                let mut state = AppState::new();
                state.set_test_engine(engine);
                state
            });
            let dashboard = serde_json::from_value(serde_json::json!({
                "schema": company_os_viewport::COMPANY_WORKFLOW_DASHBOARD_SCHEMA,
                "companyId": "bakery"
            }))
            .unwrap();
            WorkflowStoryPage::with_dashboard(state, dashboard, cx)
        });
        let tasks = vec![("bread".to_string(), "Prepare tomorrow’s orders".to_string()); 2];
        page.update(cx, |page, cx| {
            page.set_workspace_tasks("clinic".into(), tasks.clone(), cx)
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("workflow-empty").is_some());
        assert!(cx.debug_bounds("workflow-task-0").is_none());
        page.update(cx, |page, cx| {
            page.set_workspace_tasks("bakery".into(), tasks, cx)
        });
        cx.update(|window, cx| window.draw(cx).clear());
        assert!(cx.debug_bounds("workflow-task-0").is_some());
        assert!(cx.debug_bounds("workflow-task-1").is_none());
    }
}

fn replay_button(
    id: &'static str,
    label: impl Into<SharedString>,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
) -> AnyElement {
    let label = label.into();
    div()
        .id(id)
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .bg(wash)
        .cursor_pointer()
        .hover(|style| style.opacity(0.75))
        .on_click(listener)
        .text_size(px(12.0))
        .text_color(ink)
        .child(label)
        .into_any_element()
}

fn inspector_tab_button(
    id: &'static str,
    label: &'static str,
    active: bool,
    listener: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
) -> AnyElement {
    div()
        .id(id)
        .px(px(9.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .bg(if active { ink.opacity(0.08) } else { wash })
        .cursor_pointer()
        .on_click(listener)
        .text_size(px(12.0))
        .text_color(if active { ink } else { muted })
        .child(label)
        .into_any_element()
}

fn decision_envelope_summary(
    decision: &WorkflowDecisionProjection,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
) -> AnyElement {
    let blocks: Vec<AnyElement> = decision
        .presentation
        .iter()
        .map(|block| {
            label_value(
                if block.label.is_empty() {
                    &block.kind
                } else {
                    &block.label
                },
                &block.text,
                ink,
                muted,
            )
        })
        .collect();
    div()
        .mt(px(7.0))
        .p(px(8.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(border)
        .children(blocks)
        .when(decision.presentation.is_empty(), |el| el.child(label_value("Request details", "No additional description was supplied. Review the action and policy reason before deciding.", ink, muted)))
        .children(decision.choices.iter().filter(|choice| !choice.effect.is_empty()).map(|choice| {
            label_value(&format!("{} would", choice.label), &choice.effect, ink, muted)
        }))
        .child(label_value(
            "Approval request fingerprint",
            &short_digest(&decision.request_digest),
            ink,
            muted,
        ))
        .child(label_value(
            "Intended reviewers",
            &decision.audience.join(", "),
            ink,
            muted,
        ))
        .into_any_element()
}

fn short_digest(digest: &str) -> String {
    if digest.is_empty() {
        return "legacy / not digested".into();
    }
    if digest.len() <= 20 {
        return digest.to_owned();
    }
    format!("{}…{}", &digest[..12], &digest[digest.len() - 6..])
}

fn decision_button(
    id: &'static str,
    label: impl Into<SharedString>,
    tone: gpui::Hsla,
    wash: gpui::Hsla,
    border: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    div()
        .id(id)
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(border)
        .bg(wash)
        .cursor_pointer()
        .text_size(px(12.0))
        .text_color(tone)
        .child(label)
}

fn label_value(label: &str, value: &str, ink: gpui::Hsla, muted: gpui::Hsla) -> AnyElement {
    div()
        .min_w_0()
        .mt(px(10.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(muted)
                .child(SharedString::from(label.to_owned())),
        )
        .child(
            div()
                .mt(px(2.0))
                .text_size(px(13.0))
                .line_height(px(20.0))
                .text_color(ink)
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}

fn section_title(label: &'static str, faint: gpui::Hsla) -> AnyElement {
    div()
        .mt(px(15.0))
        .pt(px(10.0))
        .border_t_1()
        .border_color(faint.opacity(0.25))
        .text_size(px(12.0))
        .text_color(faint)
        .child(label)
        .into_any_element()
}

fn message_strip(message: SharedString, tone: gpui::Hsla, wash: gpui::Hsla) -> AnyElement {
    div()
        .mt(px(10.0))
        .px(px(11.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .bg(wash)
        .text_size(px(12.0))
        .line_height(px(19.0))
        .text_color(tone)
        .child(message)
        .into_any_element()
}

fn empty_panel(
    label: &'static str,
    muted: gpui::Hsla,
    wash: gpui::Hsla,
    border: gpui::Hsla,
) -> AnyElement {
    div()
        .size_full()
        .p(px(20.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(border)
        .bg(wash)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(13.0))
        .line_height(px(20.0))
        .text_color(muted)
        .child(label)
        .into_any_element()
}

fn empty_row(label: &'static str, muted: gpui::Hsla) -> AnyElement {
    div()
        .p(px(14.0))
        .text_size(px(12.0))
        .line_height(px(20.0))
        .text_color(muted)
        .child(label)
        .into_any_element()
}
