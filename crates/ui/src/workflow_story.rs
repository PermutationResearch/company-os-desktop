//! Native provider-neutral Company OS workflow graph, replay, inspector, and
//! human-decision surface. The view renders projections and server-supplied
//! legal actions only; it never infers execution or approval authority.

use std::time::Duration;

use company_os_viewport::{
    CompanyWorkflowDashboardProjection, CompanyWorkflowStoryProjection, WorkflowDecisionProjection,
    WorkflowFrameProjection, WorkflowNodeProjection, inspector_items_at, layout_workflow_graph,
    node_status_at,
};
use gpui::{AnyElement, Context, Entity, Render, SharedString, Task, Window, div, prelude::*, px};
use zeron_rpc::methods;

use crate::state::AppState;
use crate::theme::Theme;

pub struct WorkflowStoryPage {
    state: Entity<AppState>,
    dashboard: Option<CompanyWorkflowDashboardProjection>,
    selected_run_id: Option<String>,
    selected_frame_id: Option<String>,
    replay_event_seq: Option<i64>,
    playing: bool,
    playback_speed: u8,
    inspector_tab: InspectorTab,
    include_future_evidence: bool,
    armed_decision: Option<(String, String)>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    loading: bool,
    load_task: Option<Task<()>>,
    stream_task: Option<Task<()>>,
    playback_task: Option<Task<()>>,
    decision_task: Option<Task<()>>,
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
        let mut page = Self {
            state,
            dashboard: None,
            selected_run_id: None,
            selected_frame_id: None,
            replay_event_seq: None,
            playing: false,
            playback_speed: 1,
            inspector_tab: InspectorTab::Overview,
            include_future_evidence: false,
            armed_decision: None,
            error: None,
            status: None,
            loading: false,
            load_task: None,
            stream_task: None,
            playback_task: None,
            decision_task: None,
        };
        page.load(cx);
        page.start_stream(cx);
        page
    }

    fn start_stream(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        let selected_run_id = self.selected_run_id.clone();
        self.stream_task = Some(cx.spawn(async move |this, cx| {
            const RETRY_DELAY: Duration = Duration::from_secs(2);
            loop {
                let mut rx = match engine
                    .client()
                    .subscribe(
                        methods::WATCH_COMPANY_WORKFLOWS,
                        serde_json::json!({"selectedRunId": selected_run_id}),
                    )
                    .await
                {
                    Ok(rx) => rx,
                    Err(error) => {
                        if this
                            .update(cx, |page, cx| {
                                if let Some(dashboard) = page.dashboard.as_mut() {
                                    dashboard.stale = true;
                                }
                                page.status =
                                    Some(format!("Workflow stream reconnecting: {error}").into());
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
                            page.apply_dashboard(dashboard);
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
                if this
                    .update(cx, |page, cx| {
                        if let Some(dashboard) = page.dashboard.as_mut() {
                            dashboard.stale = true;
                        }
                        page.status = Some("Workflow stream disconnected; reconnecting…".into());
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

    fn apply_dashboard(&mut self, dashboard: CompanyWorkflowDashboardProjection) {
        let prior_revision = self.dashboard.as_ref().map(|value| value.revision);
        let gap = dashboard.base_revision.is_some() && dashboard.base_revision != prior_revision;
        let selected_story = dashboard.selected_story.as_ref();
        self.selected_run_id = selected_story
            .map(|story| story.run.run_id.clone())
            .or_else(|| dashboard.runs.first().map(|run| run.run_id.clone()));
        if self.selected_frame_id.as_deref().is_none_or(|frame_id| {
            selected_story
                .is_none_or(|story| !story.frames.iter().any(|frame| frame.frame_id == frame_id))
        }) {
            self.selected_frame_id = selected_story
                .and_then(active_frame)
                .map(|frame| frame.frame_id.clone());
        }
        self.status = if dashboard.stale {
            Some("Showing cached workflow state while Company OS reconnects…".into())
        } else if gap {
            Some("Workflow revision gap detected; replaced from a fresh snapshot.".into())
        } else {
            None
        };
        self.dashboard = Some(dashboard);
        self.error = None;
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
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
                        page.apply_dashboard(dashboard);
                    }
                    Err(error) => page.error = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_run(&mut self, run_id: String, cx: &mut Context<Self>) {
        if self.selected_run_id.as_deref() == Some(run_id.as_str()) {
            return;
        }
        self.selected_run_id = Some(run_id);
        self.selected_frame_id = None;
        self.replay_event_seq = None;
        self.armed_decision = None;
        self.playing = false;
        self.load(cx);
        self.start_stream(cx);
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
        cx.notify();
    }

    fn follow_live(&mut self, cx: &mut Context<Self>) {
        self.replay_event_seq = None;
        self.playing = false;
        cx.notify();
    }

    fn replay_home(&mut self, cx: &mut Context<Self>) {
        self.replay_event_seq = self
            .story()
            .and_then(|story| story.events.first())
            .map(|event| event.event_seq);
        self.playing = false;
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
        self.playing = !self.playing;
        if self.playing {
            if self.replay_event_seq.is_none() {
                self.replay_event_seq = self
                    .story()
                    .and_then(|story| story.events.first())
                    .map(|event| event.event_seq);
            }
            self.start_playback(cx);
        }
        cx.notify();
    }

    fn start_playback(&mut self, cx: &mut Context<Self>) {
        self.playback_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let delay = match this.update(cx, |page, _| page.next_playback_delay()) {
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
        if self.armed_decision.as_ref() != Some(&(approval_id.clone(), decision.clone())) {
            self.armed_decision = Some((approval_id, decision));
            self.status =
                Some("Confirm the decision below. Company OS will re-check your authority.".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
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
            self.error = Some("The displayed decision envelope is no longer available".into());
            cx.notify();
            return;
        };
        let idempotency_key = format!(
            "zeron:{}:{}:{}",
            approval_id, decision, decision_projection.request_digest
        );
        let selected_run_id = self.selected_run_id.clone();
        self.status = Some("Submitting the governed workflow decision…".into());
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
                    Err(error) => {
                        page.error = Some(error.to_string().into());
                        page.status = None;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn story(&self) -> Option<&CompanyWorkflowStoryProjection> {
        self.dashboard.as_ref()?.selected_story.as_ref()
    }
}

impl Render for WorkflowStoryPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paper: gpui::Hsla = gpui::rgb(0xdeddda).into();
        let surface: gpui::Hsla = gpui::rgb(0xfafaf7).into();
        let wash: gpui::Hsla = gpui::rgb(0xf3f3ee).into();
        let ink: gpui::Hsla = gpui::rgb(0x1b1b19).into();
        let muted: gpui::Hsla = gpui::rgb(0x6f706a).into();
        let faint: gpui::Hsla = gpui::rgb(0xa0a099).into();
        let border: gpui::Hsla = gpui::rgb(0xe2e1da).into();
        let blue: gpui::Hsla = gpui::rgb(0x536b7a).into();
        let green: gpui::Hsla = gpui::rgb(0x6f8d68).into();
        let amber: gpui::Hsla = gpui::rgb(0xb07b3d).into();
        let red: gpui::Hsla = gpui::rgb(0xb85d52).into();

        let dashboard = self.dashboard.clone();
        let story = dashboard
            .as_ref()
            .and_then(|dashboard| dashboard.selected_story.clone());
        let refresh = cx.listener(|this, _, _, cx| this.load(cx));
        let home = cx.listener(|this, _, _, cx| this.replay_home(cx));
        let previous = cx.listener(|this, _, _, cx| this.step_replay(-1, cx));
        let play = cx.listener(|this, _, _, cx| this.toggle_playback(cx));
        let next = cx.listener(|this, _, _, cx| this.step_replay(1, cx));
        let live = cx.listener(|this, _, _, cx| this.follow_live(cx));
        let speed = cx.listener(|this, _, _, cx| this.cycle_playback_speed(cx));
        let replay_seq = self.replay_event_seq;

        let run_rows: Vec<AnyElement> = dashboard
            .as_ref()
            .map(|dashboard| {
                dashboard
                    .runs
                    .iter()
                    .map(|run| {
                        let run_id = run.run_id.clone();
                        let selected = self.selected_run_id.as_deref() == Some(run.run_id.as_str());
                        let tone = status_tone(&run.status, green, amber, red, blue, faint);
                        div()
                            .id(SharedString::from(format!("workflow-run-{}", run.run_id)))
                            .px(px(12.0))
                            .py(px(11.0))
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
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(div().size(px(7.0)).rounded_full().bg(tone))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(ink)
                                            .child(SharedString::from(run.title.clone())),
                                    ),
                            )
                            .child(
                                div()
                                    .mt(px(5.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(8.5))
                                    .text_color(muted)
                                    .child(SharedString::from(run.provider.clone()))
                                    .child(SharedString::from(run.status.to_ascii_uppercase())),
                            )
                            .when_some(run.model.clone(), |el, model| {
                                el.child(
                                    div()
                                        .mt(px(3.0))
                                        .truncate()
                                        .text_size(px(8.0))
                                        .text_color(faint)
                                        .child(SharedString::from(model)),
                                )
                            })
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let graph = story
            .as_ref()
            .map(|story| {
                render_graph(
                    story,
                    self.selected_frame_id.as_deref(),
                    replay_seq,
                    surface,
                    wash,
                    ink,
                    muted,
                    faint,
                    border,
                    blue,
                    green,
                    amber,
                    red,
                    cx,
                )
            })
            .unwrap_or_else(|| empty_panel("No workflow run selected", muted, wash, border));
        let inspector = story
            .as_ref()
            .map(|story| {
                render_inspector(
                    story,
                    self.selected_frame_id.as_deref(),
                    replay_seq,
                    self.armed_decision.as_ref(),
                    self.inspector_tab,
                    self.include_future_evidence,
                    surface,
                    wash,
                    ink,
                    muted,
                    faint,
                    border,
                    green,
                    amber,
                    red,
                    cx,
                )
            })
            .unwrap_or_else(|| {
                empty_panel("Select a run to inspect its nodes", muted, wash, border)
            });
        let decision = story
            .as_ref()
            .and_then(|story| {
                story
                    .decisions
                    .iter()
                    .find(|decision| decision.status == "pending")
            })
            .cloned();
        let header_title = story
            .as_ref()
            .map(|story| story.run.title.clone())
            .unwrap_or_else(|| "Workflow control".into());
        let header_subtitle = story
            .as_ref()
            .map(|story| {
                format!(
                    "{} · {}{}",
                    story.run.provider,
                    story.run.status,
                    story
                        .run
                        .model
                        .as_deref()
                        .map(|model| format!(" · {model}"))
                        .unwrap_or_default()
                )
            })
            .unwrap_or_else(|| "Provider-neutral Company OS runs".into());

        div()
            .id("company-os-workflows")
            .size_full()
            .overflow_y_scroll()
            .bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.0))
            .pb(px(34.0))
            .px(px(34.0))
            .child(
                div()
                    .max_w(px(1320.0))
                    .mx_auto()
                    .min_h(px(720.0))
                    .p(px(24.0))
                    .rounded(px(24.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .mb(px(16.0))
                            .child(
                                div()
                                    .child(
                                        div()
                                            .text_size(px(30.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(ink)
                                            .child(SharedString::from(header_title)),
                                    )
                                    .child(
                                        div()
                                            .mt(px(4.0))
                                            .text_size(px(10.5))
                                            .text_color(muted)
                                            .child(SharedString::from(header_subtitle)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(replay_button(
                                        "workflow-replay-home",
                                        "HOME",
                                        home,
                                        wash,
                                        ink,
                                    ))
                                    .child(replay_button(
                                        "workflow-replay-previous",
                                        "←",
                                        previous,
                                        wash,
                                        ink,
                                    ))
                                    .child(replay_button(
                                        "workflow-replay-play",
                                        if self.playing { "PAUSE" } else { "PLAY" },
                                        play,
                                        wash,
                                        ink,
                                    ))
                                    .child(
                                        div()
                                            .px(px(9.0))
                                            .py(px(5.0))
                                            .rounded_full()
                                            .bg(if replay_seq.is_none() {
                                                green.opacity(0.12)
                                            } else {
                                                wash
                                            })
                                            .text_size(px(8.5))
                                            .text_color(if replay_seq.is_none() {
                                                green
                                            } else {
                                                muted
                                            })
                                            .child(SharedString::from(
                                                replay_seq
                                                    .map(|seq| format!("EVENT {seq}"))
                                                    .unwrap_or_else(|| "LIVE".into()),
                                            )),
                                    )
                                    .child(replay_button(
                                        "workflow-replay-next",
                                        "→",
                                        next,
                                        wash,
                                        ink,
                                    ))
                                    .child(replay_button(
                                        "workflow-replay-speed",
                                        format!("{}×", self.playback_speed),
                                        speed,
                                        wash,
                                        ink,
                                    ))
                                    .child(replay_button(
                                        "workflow-replay-live",
                                        "LIVE",
                                        live,
                                        wash,
                                        ink,
                                    ))
                                    .child(replay_button(
                                        "workflow-refresh",
                                        if self.loading { "…" } else { "↻" },
                                        refresh,
                                        wash,
                                        ink,
                                    )),
                            ),
                    )
                    .when_some(self.error.clone(), |el, error| {
                        el.child(message_strip(error, red, red.opacity(0.08)))
                    })
                    .when_some(self.status.clone(), |el, status| {
                        el.child(message_strip(status, blue, blue.opacity(0.08)))
                    })
                    .when_some(decision, |el, decision| {
                        el.child(render_decision_banner(
                            decision,
                            self.armed_decision.as_ref(),
                            amber,
                            red,
                            green,
                            ink,
                            muted,
                            border,
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .mt(px(14.0))
                            .h(px(575.0))
                            .flex()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .id("workflow-run-catalog")
                                    .w(px(230.0))
                                    .h_full()
                                    .flex_none()
                                    .overflow_y_scroll()
                                    .rounded(px(12.0))
                                    .border_1()
                                    .border_color(border)
                                    .children(if run_rows.is_empty() {
                                        vec![empty_row("No Company OS runs yet", muted)]
                                    } else {
                                        run_rows
                                    }),
                            )
                            .child(div().flex_1().min_w_0().h_full().child(graph))
                            .child(div().w(px(310.0)).h_full().flex_none().child(inspector)),
                    ),
            )
    }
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
            let offset = (lane as f32) * 26.0;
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
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(ink)
                                        .child(SharedString::from(node.node_id.clone())),
                                )
                                .child(
                                    div()
                                        .text_size(px(8.0))
                                        .text_color(tone)
                                        .child(SharedString::from(status.to_ascii_uppercase())),
                                ),
                        )
                        .child(
                            div()
                                .mt(px(5.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(px(8.5))
                                .text_color(muted)
                                .child(SharedString::from(node.node_kind.clone()))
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
        let offset = (branch.lane as f32) * 26.0;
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
                                .text_size(px(10.5))
                                .text_color(ink)
                                .child(SharedString::from(branch.label.clone()))
                                .child(SharedString::from(if branch.winner {
                                    "TAKEN"
                                } else {
                                    "BRANCH"
                                })),
                        )
                        .child(
                            div()
                                .mt(px(4.0))
                                .text_size(px(8.0))
                                .text_color(muted)
                                .child(SharedString::from(format!(
                                    "lane {} · {}",
                                    branch.lane, branch.state
                                ))),
                        ),
                )
                .into_any_element(),
        );
    }
    div()
        .id("workflow-live-graph")
        .size_full()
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
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child("LIVE GRAPH"),
                )
                .child(
                    div()
                        .text_size(px(8.5))
                        .text_color(faint)
                        .child(SharedString::from(format!(
                            "{} NODES · {} LANES",
                            story.nodes.len(),
                            layout.lane_count
                        ))),
                ),
        )
        .children(if rows.is_empty() {
            vec![empty_row("This run has no durable workflow frames", muted)]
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
                .text_size(px(10.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child("NODE INSPECTOR"),
        )
        .child(
            div()
                .mt(px(10.0))
                .flex()
                .flex_wrap()
                .gap(px(4.0))
                .child(inspector_tab_button(
                    "inspector-overview",
                    "OVERVIEW",
                    inspector_tab == InspectorTab::Overview,
                    overview,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-trace",
                    "TRACE",
                    inspector_tab == InspectorTab::Trace,
                    trace_tab,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-conversation",
                    "CONVERSATION",
                    inspector_tab == InspectorTab::Conversation,
                    conversation_tab,
                    wash,
                    ink,
                    muted,
                ))
                .child(inspector_tab_button(
                    "inspector-receipts",
                    "RECEIPTS / POLICY",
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
        content = content.child(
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
                .text_size(px(8.0))
                .text_color(if include_future_evidence {
                    amber
                } else {
                    muted
                })
                .child(if include_future_evidence {
                    "FULL RUN EVIDENCE · SPOILERS ON"
                } else {
                    "REPLAY-BOUNDED · SHOW FULL RUN"
                }),
        );
        if visible.is_empty() {
            content = content.child(empty_row("No evidence in the current replay scope", muted));
        } else {
            for item in visible {
                content = content.child(
                    div()
                        .mt(px(8.0))
                        .p(px(9.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(border)
                        .child(label_value("Record", &item.title, ink, muted))
                        .child(label_value("Detail", &item.summary, ink, muted))
                        .when_some(item.event_seq, |el, seq| {
                            el.child(label_value("Event", &format!("#{seq}"), ink, muted))
                        })
                        .when_some(item.digest.clone(), |el, digest| {
                            el.child(label_value("Digest", &short_digest(&digest), ink, muted))
                        })
                        .when_some(item.timestamp.clone(), |el, timestamp| {
                            el.child(label_value("Time", &timestamp, ink, muted))
                        }),
                );
            }
        }
        if inspector_tab == InspectorTab::Receipts {
            if let Some(decision) = story.decisions.first() {
                content = content
                    .child(section_title("DECISION BINDING", faint))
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
    content = content.child(
        div()
            .mt(px(12.0))
            .p(px(11.0))
            .rounded(px(9.0))
            .bg(wash)
            .child(label_value(
                "CONTROL",
                &story.controller.next_action,
                ink,
                muted,
            ))
            .child(label_value(
                "STATUS",
                &format!(
                    "{} · {}{}",
                    story.controller.status,
                    story.controller.outcome,
                    if story.controller.terminal {
                        " · terminal"
                    } else {
                        ""
                    }
                ),
                ink,
                muted,
            ))
            .when_some(story.controller.blocker.clone(), |el, blocker| {
                el.child(label_value("BLOCKER", &blocker, red, muted))
            }),
    );
    if let Some(replay_seq) = replay_seq
        && let Some(event) = story
            .events
            .iter()
            .filter(|event| event.event_seq <= replay_seq)
            .max_by_key(|event| event.event_seq)
    {
        content = content
            .child(section_title("REPLAY EVENT", faint))
            .child(label_value(
                "Event",
                &format!("#{} · {}", event.event_seq, event.event_type),
                ink,
                muted,
            ))
            .child(label_value("Phase", &event.phase, ink, muted))
            .when_some(event.backend.clone(), |el, backend: String| {
                el.child(label_value("Backend", &backend, ink, muted))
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
            .child(label_value("Time", &event.timestamp, ink, muted));
    }
    if let Some(frame) = frame {
        content = content
            .child(section_title("FRAME", faint))
            .child(label_value("Node", &frame.node_id, ink, muted))
            .child(label_value("Kind", &frame.node_kind, ink, muted))
            .child(label_value("Status", &frame.status, ink, muted))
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
                el.child(label_value("Producer", &actor, ink, muted))
            })
            .when_some(frame.reviewer_actor.clone(), |el, actor: String| {
                el.child(label_value("Reviewer", &actor, ink, muted))
            })
            .when_some(frame.wait.clone(), |el, wait| {
                el.child(section_title("WAIT", faint))
                    .child(label_value("Predicate", &wait.predicate, amber, muted))
                    .child(label_value(
                        "Checks",
                        &wait.evaluation_count.to_string(),
                        ink,
                        muted,
                    ))
            })
            .child(section_title("EVIDENCE", faint))
            .child(label_value(
                "References",
                &(frame.evidence_refs.len() + frame.output_refs.len()).to_string(),
                ink,
                muted,
            ));
    }
    content = content
        .child(section_title("ECONOMICS", faint))
        .child(label_value(
            "Tokens",
            &story.economics.total_tokens.to_string(),
            ink,
            muted,
        ))
        .when_some(story.economics.cost_usd, |el, cost| {
            el.child(label_value("Cost", &format!("${cost:.4}"), green, muted))
        })
        .when(!story.economics.providers.is_empty(), |el| {
            el.child(label_value(
                "Providers",
                &story.economics.providers.join(", "),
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
            .child(section_title("HUMAN DECISION", faint))
            .child(label_value("Risk", &decision.risk_level, amber, muted))
            .child(label_value("Reason", &decision.policy_reason, ink, muted))
            .child(decision_envelope_summary(&decision, ink, muted, border))
            .child(decision_controls(
                decision,
                armed_decision,
                green,
                red,
                wash,
                ink,
                border,
                cx,
            ));
    }
    content.into_any_element()
}

fn render_decision_banner(
    decision: WorkflowDecisionProjection,
    armed: Option<&(String, String)>,
    amber: gpui::Hsla,
    red: gpui::Hsla,
    green: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    border: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    div()
        .mt(px(12.0))
        .p(px(12.0))
        .rounded(px(11.0))
        .border_1()
        .border_color(amber.opacity(0.45))
        .bg(amber.opacity(0.08))
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(div().size(px(8.0)).rounded_full().bg(amber))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(SharedString::from(format!(
                            "Decision required · {} risk",
                            decision.risk_level
                        ))),
                )
                .child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(9.5))
                        .text_color(muted)
                        .child(SharedString::from(decision.policy_reason.clone())),
                ),
        )
        .child(decision_controls(
            decision,
            armed,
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
    green: gpui::Hsla,
    red: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    border: gpui::Hsla,
    cx: &mut Context<WorkflowStoryPage>,
) -> AnyElement {
    if !decision.can_decide {
        return div()
            .mt(px(8.0))
            .text_size(px(8.5))
            .text_color(red)
            .child("Company OS did not offer a legal decision action")
            .into_any_element();
    }
    let approve_armed = armed == Some(&(decision.approval_id.clone(), "approved".to_owned()));
    let reject_armed = armed == Some(&(decision.approval_id.clone(), "rejected".to_owned()));
    let approve_label = decision
        .choices
        .iter()
        .find(|choice| choice.id == "approved")
        .map(|choice| choice.label.to_ascii_uppercase())
        .unwrap_or_else(|| "APPROVE".into());
    let reject_label = decision
        .choices
        .iter()
        .find(|choice| choice.id == "rejected")
        .map(|choice| choice.label.to_ascii_uppercase())
        .unwrap_or_else(|| "REJECT".into());
    let approval_id = decision.approval_id.clone();
    let rejection_id = decision.approval_id.clone();
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            decision_button(
                "workflow-approve",
                if approve_armed {
                    "CONFIRM APPROVE".into()
                } else {
                    approve_label
                },
                if approve_armed { green } else { ink },
                wash,
                border,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.decide(approval_id.clone(), "approved".into(), cx)
            })),
        )
        .child(
            decision_button(
                "workflow-reject",
                if reject_armed {
                    "CONFIRM REJECT".into()
                } else {
                    reject_label
                },
                red,
                wash,
                border,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.decide(rejection_id.clone(), "rejected".into(), cx)
            })),
        )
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
        "waiting" | "pending" | "paused" => amber,
        "error" | "failed" | "cancelled" | "canceled" => red,
        "running" | "active" | "in_progress" => blue,
        _ => faint,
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
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(wash)
        .cursor_pointer()
        .hover(|style| style.opacity(0.75))
        .on_click(listener)
        .text_size(px(8.5))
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
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(if active { ink.opacity(0.08) } else { wash })
        .cursor_pointer()
        .on_click(listener)
        .text_size(px(7.0))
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
        .child(label_value(
            "Fingerprint",
            &short_digest(&decision.request_digest),
            ink,
            muted,
        ))
        .child(label_value(
            "Audience",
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
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(border)
        .bg(wash)
        .cursor_pointer()
        .text_size(px(8.0))
        .text_color(tone)
        .child(label)
}

fn label_value(label: &str, value: &str, ink: gpui::Hsla, muted: gpui::Hsla) -> AnyElement {
    div()
        .mt(px(7.0))
        .child(
            div()
                .text_size(px(7.5))
                .text_color(muted)
                .child(SharedString::from(label.to_ascii_uppercase())),
        )
        .child(
            div()
                .mt(px(2.0))
                .text_size(px(10.0))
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
        .text_size(px(8.0))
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
        .text_size(px(9.5))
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
        .rounded(px(12.0))
        .border_1()
        .border_color(border)
        .bg(wash)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .text_color(muted)
        .child(label)
        .into_any_element()
}

fn empty_row(label: &'static str, muted: gpui::Hsla) -> AnyElement {
    div()
        .p(px(14.0))
        .text_size(px(10.0))
        .text_color(muted)
        .child(label)
        .into_any_element()
}
