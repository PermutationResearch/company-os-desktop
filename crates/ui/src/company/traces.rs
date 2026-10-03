//! Native Company OS trace explorer and conversational debugger.
//!
//! Company OS remains the authority for traces, run evidence, and AgentChat.
//! This surface keeps only an operator-facing delivery outbox so a question
//! survives a desktop crash between enqueue and obtain.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, Render, SharedString, Subscription, Task, Window,
    div, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zeron_proto::GitHistoryCommit;
use zeron_rpc::methods;

use crate::composer::{ComposerInput, ComposerInputEvent};
use crate::data_table::{Cell, Column, DataTable, Row, Tone, format_nanos};
use crate::state::AppState;
use crate::theme::Theme;
use crate::waterfall::{Waterfall, WaterfallSpan};

const TRACE_SOURCE: &str = "source=otel-v1-apm-span-*";
const TRACE_STATE_FILE: &str = "company-os-trace-debugger.json";
const TRACE_STATE_SCHEMA: &str = "company-os.trace-debugger-state.v1";
static TRACE_STATE_LOCK: Mutex<()> = Mutex::new(());
const LATEST_TRACE_STATEMENT: &str = "source=otel-v1-apm-span-* | where `attributes.gen_ai.operation.name` = 'invoke_agent' | fields traceId, spanId, name, startTime, endTime, durationInNanos, `attributes.gen_ai.agent.name`, `attributes.hsm.run_id`, `attributes.hsm.task_id`, `attributes.hsm.run_status`, `attributes.hsm.error_code`, `attributes.gen_ai.usage.input_tokens`, `attributes.gen_ai.usage.output_tokens`, `attributes.hsm.usage.total_tokens`, `attributes.hsm.usage.cost_usd`, `attributes.hsm.context.window_tokens` | sort - endTime";

fn trace_statement_for_question(question: &str) -> String {
    let trimmed = question.trim();
    if trimmed.to_ascii_lowercase().starts_with("source=")
        && !trimmed.contains(';')
        && trimmed.split('|').next().is_some_and(|source| {
            source
                .split_whitespace()
                .collect::<String>()
                .eq_ignore_ascii_case(TRACE_SOURCE)
        })
    {
        return trimmed.to_owned();
    }
    if let Some(trace_id) = trimmed
        .split(|character: char| !character.is_ascii_hexdigit())
        .find(|part| part.len() == 32)
    {
        return trace_spans_statement(trace_id);
    }
    let normalized = trimmed.to_ascii_lowercase();
    if normalized.contains("model")
        && (normalized.contains("no tool") || normalized.contains("without tool"))
    {
        return format!(
            "{TRACE_SOURCE} | stats count(eval(`attributes.gen_ai.operation.name`='chat')) as chats, count(eval(`attributes.gen_ai.operation.name`='execute_tool')) as tools by traceId | where chats >= 1 AND tools = 0 | sort - chats"
        );
    }
    if normalized.contains("tool") && (normalized.contains("fail") || normalized.contains("error"))
    {
        return format!(
            "{TRACE_SOURCE} | where `attributes.gen_ai.operation.name` = 'execute_tool' AND `attributes.hsm.tool.success` = false | fields traceId, spanId, name, startTime, endTime, durationInNanos, `attributes.hsm.run_id`, `attributes.gen_ai.tool.name`, `attributes.hsm.error_code` | sort - endTime"
        );
    }
    if normalized.contains("slow") || normalized.contains("latency") {
        return LATEST_TRACE_STATEMENT.replace("sort - endTime", "sort - durationInNanos");
    }
    if normalized.contains("quality")
        || normalized.contains("eval")
        || normalized.contains("verdict")
    {
        return format!(
            "{TRACE_SOURCE} | where `attributes.gen_ai.operation.name` = 'invoke_agent' AND isnotnull(`attributes.eval.verdict`) | fields traceId, endTime, `attributes.hsm.run_id`, `attributes.gen_ai.agent.name`, `attributes.eval.verdict`, `attributes.eval.score`, `attributes.eval.scorer.version` | sort - endTime"
        );
    }
    if normalized.contains("cancel") {
        return LATEST_TRACE_STATEMENT.replace(
            "| fields",
            "AND `attributes.hsm.run_status` = 'cancelled' | fields",
        );
    }
    if normalized.contains("fail") || normalized.contains("error") || normalized.contains("why") {
        return LATEST_TRACE_STATEMENT.replace(
            "| fields",
            "AND `attributes.hsm.run_status` = 'error' | fields",
        );
    }
    LATEST_TRACE_STATEMENT.to_owned()
}

fn trace_spans_statement(trace_id: &str) -> String {
    format!(
        "{TRACE_SOURCE} | where traceId = '{trace_id}' | fields traceId, spanId, parentSpanId, name, startTime, endTime, durationInNanos, `attributes.hsm.run_id`, `attributes.gen_ai.operation.name`, `attributes.gen_ai.request.model`, `attributes.gen_ai.provider.name`, `attributes.gen_ai.tool.name`, `attributes.gen_ai.usage.input_tokens`, `attributes.gen_ai.usage.output_tokens`, `attributes.hsm.usage.total_tokens`, `attributes.hsm.usage.cost_usd`, `attributes.hsm.context.window_tokens`, `attributes.hsm.tool.success`, `attributes.hsm.error_code` | sort startTime"
    )
}

fn investigation_statement(question: &str, selected_trace_id: Option<&str>) -> String {
    selected_trace_id
        .filter(|trace_id| {
            trace_id.len() == 32 && trace_id.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(trace_spans_statement)
        .unwrap_or_else(|| trace_statement_for_question(question))
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LiveRun {
    run_id: Option<String>,
    task_id: Option<String>,
    trace_id: String,
    name: String,
    agent_name: String,
    status: String,
    started_at: Option<String>,
    ended_at: Option<String>,
    duration_nanos: Option<i64>,
    spans: BTreeMap<String, Value>,
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn reduce_trace_event(runs: &mut BTreeMap<String, LiveRun>, event: &Value) {
    let kind = event
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "reset" {
        runs.clear();
        return;
    }
    let Some(trace_id) = string_field(event, "traceId") else {
        return;
    };
    let run = runs.entry(trace_id.clone()).or_insert_with(|| LiveRun {
        trace_id,
        status: "running".into(),
        ..LiveRun::default()
    });
    if let Some(value) = string_field(event, "runId") {
        run.run_id = Some(value);
    }
    if let Some(value) = string_field(event, "taskId") {
        run.task_id = Some(value);
    }
    if let Some(value) = string_field(event, "name") {
        run.name = value;
    }
    if let Some(value) = string_field(event, "agentName") {
        run.agent_name = value;
    }
    if matches!(kind, "run_started" | "run_ended") {
        if let Some(value) = string_field(event, "status") {
            run.status = value;
        }
        if let Some(value) = string_field(event, "startedAt") {
            run.started_at = Some(value);
        }
        if let Some(value) = string_field(event, "endedAt") {
            run.ended_at = Some(value);
        }
        if let Some(value) = event.get("durationInNanos").and_then(Value::as_i64) {
            run.duration_nanos = Some(value);
        }
    }
    if let Some(span_id) = string_field(event, "spanId") {
        let first_sequence = run
            .spans
            .get(&span_id)
            .and_then(|existing| {
                existing
                    .get("_firstSequence")
                    .or_else(|| existing.get("sequence"))
            })
            .and_then(Value::as_u64)
            .or_else(|| event.get("sequence").and_then(Value::as_u64));
        let mut merged = run
            .spans
            .get(&span_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(update) = event.as_object() {
            for (key, value) in update {
                if !value.is_null() {
                    // The ending event timestamps when the span finished. Keep
                    // the first observed start so the sequence remains honest.
                    if key == "startedAt" && merged.contains_key(key) {
                        continue;
                    }
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        if let Some(sequence) = first_sequence {
            merged.insert("_firstSequence".into(), json!(sequence));
        }
        run.spans.insert(span_id, Value::Object(merged));
    }
}

fn ordered_span_values(mut values: Vec<Value>) -> Vec<Value> {
    values.sort_by(|left, right| {
        let sequence = |value: &Value| {
            value
                .get("_firstSequence")
                .or_else(|| value.get("sequence"))
                .and_then(Value::as_u64)
        };
        match (sequence(left), sequence(right)) {
            (Some(left), Some(right)) => left.cmp(&right),
            _ => {
                let started = |value: &Value| {
                    ["startedAt", "startTime", "start_time"]
                        .into_iter()
                        .find_map(|key| value.get(key))
                        .map(value_text)
                        .unwrap_or_default()
                };
                started(left)
                    .cmp(&started(right))
                    .then_with(|| string_field(left, "spanId").cmp(&string_field(right, "spanId")))
            }
        }
    });
    values
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TraceQueryProjection {
    schema: String,
    company_id: String,
    source: String,
    row_count: usize,
    observed_at: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    columns: Vec<Value>,
    #[serde(default)]
    rows: Vec<Map<String, Value>>,
}

impl TraceQueryProjection {
    fn parse(value: Value) -> Result<Self, String> {
        let projection: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        if projection.schema != "hsm.company_os.trace_query.v1"
            || projection.source != "otel-v1-apm-span-*"
            || projection.company_id.trim().is_empty()
            || projection.rows.len() > 200
            || projection.columns.len() > 64
        {
            return Err("Company OS returned an invalid trace projection".into());
        }
        Ok(projection)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueuedQuestion {
    id: String,
    question: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingDelivery {
    idempotency_key: String,
    question: String,
    thread_id: Option<String>,
    content: Option<String>,
    #[serde(default)]
    allowed_citations: Vec<Citation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DurableDebuggerState {
    schema: String,
    thread_id: Option<String>,
    pending: Option<PendingDelivery>,
    queued: Vec<QueuedQuestion>,
}

impl Default for DurableDebuggerState {
    fn default() -> Self {
        Self {
            schema: TRACE_STATE_SCHEMA.into(),
            thread_id: None,
            pending: None,
            queued: Vec::new(),
        }
    }
}

fn load_durable_state_unlocked(path: Option<&Path>) -> DurableDebuggerState {
    path.and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<DurableDebuggerState>(&text).ok())
        .filter(|state| state.schema == TRACE_STATE_SCHEMA)
        .unwrap_or_default()
}

fn load_durable_state(path: Option<&Path>) -> DurableDebuggerState {
    let _guard = TRACE_STATE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    load_durable_state_unlocked(path)
}

fn save_durable_state_unlocked(
    path: Option<&Path>,
    state: &DurableDebuggerState,
) -> Result<(), String> {
    let Some(path) = path else { return Ok(()) };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension("json.tmp");
    let content = serde_json::to_vec_pretty(state).map_err(|error| error.to_string())?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|error| error.to_string())?;
    file.write_all(&content)
        .map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, path).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn save_durable_state(path: Option<&Path>, state: &DurableDebuggerState) -> Result<(), String> {
    let _guard = TRACE_STATE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    save_durable_state_unlocked(path, state)
}

fn update_durable_state(
    path: Option<&Path>,
    update: impl FnOnce(&mut DurableDebuggerState),
) -> Result<DurableDebuggerState, String> {
    let _guard = TRACE_STATE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut state = load_durable_state_unlocked(path);
    update(&mut state);
    save_durable_state_unlocked(path, &state)?;
    Ok(state)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum CitationKind {
    Run,
    Trace,
    Span,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Citation {
    kind: CitationKind,
    id: String,
}

fn extract_citations(answer: &str) -> Vec<Citation> {
    let mut citations = Vec::new();
    for (offset, _) in answer.match_indices('[') {
        let suffix = &answer[offset + 1..];
        let Some(end) = suffix.find(']') else {
            continue;
        };
        let token = &suffix[..end];
        let Some((kind, id)) = token.split_once(':') else {
            continue;
        };
        let kind = match kind {
            "run" if uuid::Uuid::parse_str(id).is_ok() => CitationKind::Run,
            "trace" if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
                CitationKind::Trace
            }
            "span" if id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
                CitationKind::Span
            }
            _ => continue,
        };
        let citation = Citation {
            kind,
            id: id.to_owned(),
        };
        if !citations.contains(&citation) {
            citations.push(citation);
        }
    }
    citations
}

fn validated_citations(answer: &str, allowed: &[Citation]) -> Vec<Citation> {
    extract_citations(answer)
        .into_iter()
        .filter(|citation| allowed.is_empty() || allowed.contains(citation))
        .collect()
}

fn evidence_citations(
    traces: &TraceQueryProjection,
    evidence: &[Value],
    trace_id: Option<&str>,
    run_id: Option<&str>,
) -> Vec<Citation> {
    fn collect(value: &Value, citations: &mut Vec<Citation>) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if let Some(id) = value.as_str() {
                        let normalized = key.replace('_', "").to_ascii_lowercase();
                        let kind = match normalized.as_str() {
                            "runid" if uuid::Uuid::parse_str(id).is_ok() => Some(CitationKind::Run),
                            "traceid"
                                if id.len() == 32
                                    && id.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                            {
                                Some(CitationKind::Trace)
                            }
                            "spanid"
                                if id.len() == 16
                                    && id.bytes().all(|byte| byte.is_ascii_hexdigit()) =>
                            {
                                Some(CitationKind::Span)
                            }
                            _ => None,
                        };
                        if let Some(kind) = kind {
                            let citation = Citation {
                                kind,
                                id: id.to_owned(),
                            };
                            if !citations.contains(&citation) {
                                citations.push(citation);
                            }
                        }
                    }
                    collect(value, citations);
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(value, citations);
                }
            }
            _ => {}
        }
    }

    let mut citations = Vec::new();
    if let Some(run_id) = run_id
        && uuid::Uuid::parse_str(run_id).is_ok()
    {
        citations.push(Citation {
            kind: CitationKind::Run,
            id: run_id.to_owned(),
        });
    }
    if let Some(trace_id) = trace_id
        && trace_id.len() == 32
        && trace_id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        citations.push(Citation {
            kind: CitationKind::Trace,
            id: trace_id.to_owned(),
        });
    }
    for row in &traces.rows {
        collect(&Value::Object(row.clone()), &mut citations);
    }
    for value in evidence {
        collect(value, &mut citations);
    }
    citations
}

#[derive(Clone, Debug)]
struct Investigation {
    question: String,
    answer: Option<String>,
    error: Option<String>,
    trace_id: Option<String>,
    run_id: Option<String>,
    citations: Vec<Citation>,
}

/// Native controls for the governed AgentChat selector. The desktop transmits
/// this one turn preference to the authenticated Company OS broker; it does
/// not alter its local harness, provider, tools, or approval power.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkillSelectionMode {
    Off,
    Recommend,
    AutoLoad,
}

impl SkillSelectionMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Recommend => "recommend",
            Self::AutoLoad => "auto_load",
        }
    }
}

#[derive(Clone, Debug)]
struct SkillSelectionNotice {
    mode: SkillSelectionMode,
    status: String,
    selected_name: Option<String>,
}

fn parse_skill_selection_notice(value: &Value) -> Option<SkillSelectionNotice> {
    let selection = value.get("skillSelection")?.as_object()?;
    let mode = match selection.get("mode")?.as_str()? {
        "off" => SkillSelectionMode::Off,
        "recommend" => SkillSelectionMode::Recommend,
        "auto_load" => SkillSelectionMode::AutoLoad,
        _ => return None,
    };
    let status = selection.get("status")?.as_str()?.to_owned();
    let selected_name = selection
        .get("selectedSkill")
        .and_then(Value::as_object)
        .and_then(|skill| skill.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(SkillSelectionNotice {
        mode,
        status,
        selected_name,
    })
}

/// An immutable Git commit already bound to a Company OS run by the governed
/// VCS rewind ledger. The desktop never infers this from a current checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TraceGitCommit {
    sha: String,
    phase_boundary: String,
}

fn is_git_commit_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Pull only Git commit identities out of the server-authoritative run story.
/// Jujutsu change IDs deliberately stay out of this list: the existing History
/// pane is a Git surface and must not pretend to resolve a different VCS.
fn trace_git_commits(run_story: &Value) -> Vec<TraceGitCommit> {
    let rewind_points = run_story
        .pointer("/evidence/receipts/rewind_points")
        .or_else(|| run_story.pointer("/receipts/rewind_points"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let mut commits = Vec::new();
    for point in rewind_points {
        if point.get("backend").and_then(Value::as_str) != Some("git") {
            continue;
        }
        let Some(sha) = point.get("vcs_commit_id").and_then(Value::as_str) else {
            continue;
        };
        if !is_git_commit_sha(sha)
            || commits
                .iter()
                .any(|commit: &TraceGitCommit| commit.sha == sha)
        {
            continue;
        }
        commits.push(TraceGitCommit {
            sha: sha.to_owned(),
            phase_boundary: point
                .get("phase_boundary")
                .and_then(Value::as_str)
                .unwrap_or("recorded")
                .to_owned(),
        });
    }
    commits
}

pub enum TraceExplorerEvent {
    /// Open the exact Git commit evidenced by the selected trace in the
    /// existing pinned commit-diff surface.
    OpenGitCommit(GitHistoryCommit),
}

impl EventEmitter<TraceExplorerEvent> for TraceExplorerPage {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamState {
    Connecting,
    Live,
    Reconnecting,
}

pub struct TraceExplorerPage {
    state: Entity<AppState>,
    question: Entity<ComposerInput>,
    latest: Option<TraceQueryProjection>,
    spans: Option<TraceQueryProjection>,
    live_runs: BTreeMap<String, LiveRun>,
    selected_trace_id: Option<String>,
    selected_run_id: Option<String>,
    selected_span_id: Option<String>,
    git_commits: Vec<TraceGitCommit>,
    stream_state: StreamState,
    error: Option<SharedString>,
    asking: bool,
    skill_selection_mode: SkillSelectionMode,
    skill_selection: Option<SkillSelectionNotice>,
    show_skill_selection_modes: bool,
    messages: Vec<Investigation>,
    durable: DurableDebuggerState,
    durable_path: Option<PathBuf>,
    refresh_task: Option<Task<()>>,
    watch_task: Option<Task<()>>,
    ask_task: Option<Task<()>>,
    _input_subscription: Subscription,
    _submit_subscription: Subscription,
}

impl TraceExplorerPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let question = cx.new(|cx| {
            ComposerInput::new(
                "Ask why a run failed, compare frames, or preview replay…",
                cx,
            )
        });
        let subscription = cx.observe(&question, |_, _, cx| cx.notify());
        let submit_subscription = cx.subscribe(&question, |page: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Submitted) {
                page.submit_question(cx);
            }
        });
        let durable_path = state
            .read(cx)
            .data_dir
            .as_ref()
            .map(|path| path.join(TRACE_STATE_FILE));
        let durable = load_durable_state(durable_path.as_deref());
        let mut page = Self {
            state,
            question,
            latest: None,
            spans: None,
            live_runs: BTreeMap::new(),
            selected_trace_id: None,
            selected_run_id: None,
            selected_span_id: None,
            git_commits: Vec::new(),
            stream_state: StreamState::Connecting,
            error: None,
            asking: false,
            skill_selection_mode: SkillSelectionMode::Recommend,
            skill_selection: None,
            show_skill_selection_modes: false,
            messages: Vec::new(),
            durable,
            durable_path,
            refresh_task: None,
            watch_task: None,
            ask_task: None,
            _input_subscription: subscription,
            _submit_subscription: submit_subscription,
        };
        page.refresh(cx);
        page.watch(cx);
        page.resume_outbox(cx);
        page
    }

    fn persist(&self) {
        let snapshot = self.durable.clone();
        if let Err(error) = update_durable_state(self.durable_path.as_deref(), move |saved| {
            let mut next = snapshot;
            if next.thread_id.is_none() {
                next.thread_id = saved.thread_id.clone();
            }
            if let (Some(current), Some(previous)) = (&mut next.pending, &saved.pending)
                && current.idempotency_key == previous.idempotency_key
            {
                if current.content.is_none() {
                    current.content.clone_from(&previous.content);
                }
                if current.thread_id.is_none() {
                    current.thread_id.clone_from(&previous.thread_id);
                }
            }
            *saved = next;
        }) {
            tracing::warn!(%error, "could not persist trace debugger delivery state");
        }
    }

    fn resume_outbox(&mut self, cx: &mut Context<Self>) {
        if self.asking || self.state.read(cx).engine().is_none() {
            return;
        }
        if self.durable.pending.is_some() {
            self.retry_pending(cx);
        } else if !self.durable.queued.is_empty() {
            let next = self.durable.queued.remove(0);
            self.persist();
            self.start_question(next.question, None, cx);
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Connecting to the Company OS trace service…".into());
            cx.notify();
            return;
        };
        self.resume_outbox(cx);
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::QUERY_COMPANY_TRACES,
                    json!({
                        "statement": LATEST_TRACE_STATEMENT,
                        "limit": 100,
                    }),
                )
                .await
                .and_then(|value| {
                    TraceQueryProjection::parse(value).map_err(zeron_rpc::RpcError::Failed)
                });
            this.update(cx, |page, cx| {
                match result {
                    Ok(projection) => {
                        page.latest = Some(projection);
                        page.error = None;
                    }
                    Err(error) => {
                        page.error = Some(format!("Trace history is unavailable: {error}").into())
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Some(engine) = state.read_with(cx, |state, _| state.engine().cloned()) else {
                    if this
                        .update(cx, |page, cx| {
                            page.stream_state = StreamState::Reconnecting;
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    continue;
                };
                let mut stream = match engine
                    .client()
                    .subscribe(methods::WATCH_COMPANY_TRACES, json!({}))
                    .await
                {
                    Ok(stream) => stream,
                    Err(_) => {
                        if this
                            .update(cx, |page, cx| {
                                page.stream_state = StreamState::Reconnecting;
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        continue;
                    }
                };
                if this
                    .update(cx, |page, cx| {
                        page.stream_state = StreamState::Live;
                        page.resume_outbox(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                while let Some(event) = stream.recv().await {
                    let is_error = event.get("kind").and_then(Value::as_str) == Some("error");
                    if this
                        .update(cx, |page, cx| {
                            reduce_trace_event(&mut page.live_runs, &event);
                            if is_error {
                                page.stream_state = StreamState::Reconnecting;
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                    if is_error {
                        break;
                    }
                }
                if this
                    .update(cx, |page, cx| {
                        page.stream_state = StreamState::Reconnecting;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
            }
        }));
    }

    fn select_trace(&mut self, trace_id: String, run_id: Option<String>, cx: &mut Context<Self>) {
        self.selected_trace_id = Some(trace_id.clone());
        self.selected_run_id = run_id.clone();
        self.selected_span_id = None;
        self.git_commits.clear();
        self.spans = None;
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            cx.notify();
            return;
        };
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            let spans = engine
                .client()
                .call(
                    methods::QUERY_COMPANY_TRACES,
                    json!({
                        "statement": trace_spans_statement(&trace_id),
                        "limit": 200,
                    }),
                )
                .await
                .and_then(|value| {
                    TraceQueryProjection::parse(value).map_err(zeron_rpc::RpcError::Failed)
                });
            let story = match run_id
                .as_deref()
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            {
                Some(run_id) => engine
                    .client()
                    .call(methods::READ_COMPANY_RUN_STORY, json!({ "runId": run_id }))
                    .await
                    .ok(),
                None => None,
            };
            this.update(cx, |page, cx| {
                match spans {
                    Ok(projection) => page.spans = Some(projection),
                    Err(error) => {
                        page.error = Some(format!("Span sequence is unavailable: {error}").into())
                    }
                }
                page.git_commits = story.as_ref().map(trace_git_commits).unwrap_or_default();
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn queue_question(&mut self, question: String, cx: &mut Context<Self>) {
        let question = question.trim().to_owned();
        if question.is_empty() {
            return;
        }
        self.question.update(cx, |input, cx| input.set_text("", cx));
        if self.asking {
            self.durable.queued.push(QueuedQuestion {
                id: uuid::Uuid::new_v4().to_string(),
                question,
            });
            if self.durable.queued.len() > 20 {
                self.durable.queued.remove(0);
            }
            self.persist();
            cx.notify();
            return;
        }
        self.start_question(question, None, cx);
    }

    fn submit_question(&mut self, cx: &mut Context<Self>) {
        let question = self.question.read(cx).text().to_owned();
        self.queue_question(question, cx);
    }

    fn set_skill_selection_mode(&mut self, mode: SkillSelectionMode, cx: &mut Context<Self>) {
        if self.asking {
            return;
        }
        self.skill_selection_mode = mode;
        self.skill_selection = None;
        self.show_skill_selection_modes = false;
        cx.notify();
    }

    fn retry_pending(&mut self, cx: &mut Context<Self>) {
        if self.asking {
            return;
        }
        let saved = load_durable_state(self.durable_path.as_deref());
        if saved.pending.is_some() {
            self.durable = saved;
        }
        if let Some(pending) = self.durable.pending.clone() {
            self.start_question(pending.question.clone(), Some(pending), cx);
        }
    }

    fn start_question(
        &mut self,
        question: String,
        recovered: Option<PendingDelivery>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error =
                Some("Company OS is not connected; the question remains queued locally.".into());
            if recovered.is_none() {
                self.durable.queued.insert(
                    0,
                    QueuedQuestion {
                        id: uuid::Uuid::new_v4().to_string(),
                        question,
                    },
                );
                self.persist();
            }
            cx.notify();
            return;
        };
        let pending = recovered.unwrap_or_else(|| PendingDelivery {
            idempotency_key: format!("native-trace-debug-{}", uuid::Uuid::new_v4()),
            question: question.clone(),
            thread_id: self.durable.thread_id.clone(),
            content: None,
            allowed_citations: Vec::new(),
        });
        self.durable.pending = Some(pending.clone());
        self.persist();
        self.asking = true;
        self.messages.push(Investigation {
            question: question.clone(),
            answer: None,
            error: None,
            trace_id: self.selected_trace_id.clone(),
            run_id: self.selected_run_id.clone(),
            citations: Vec::new(),
        });
        let selected_trace_id = self.selected_trace_id.clone();
        let selected_run_id = self.selected_run_id.clone();
        let skill_selection_mode = self.skill_selection_mode;
        let durable_path = self.durable_path.clone();
        self.ask_task = Some(cx.spawn(async move |this, cx| {
            let result = run_investigation(
                engine.client(),
                &question,
                selected_trace_id,
                selected_run_id,
                skill_selection_mode,
                pending,
                durable_path.as_deref(),
            )
            .await;
            this.update(cx, |page, cx| {
                page.asking = false;
                let last = page.messages.last_mut();
                match result {
                    Ok(outcome) => {
                        page.durable.thread_id = Some(outcome.thread_id.clone());
                        page.durable.pending = None;
                        page.skill_selection = outcome.skill_selection;
                        if let Some(message) = last {
                            message.answer = Some(outcome.answer);
                            message.trace_id = outcome.trace_id;
                            message.run_id = outcome.run_id;
                            message.citations = outcome.citations;
                        }
                        page.error = None;
                    }
                    Err(error) => {
                        if let Some(message) = last {
                            message.error = Some(error.clone());
                        }
                        page.error = Some(
                            "The question is saved locally. Retry when Company OS is reachable."
                                .into(),
                        );
                    }
                }
                if page.durable.pending.is_none() {
                    page.persist();
                }
                if page.durable.pending.is_none() && !page.durable.queued.is_empty() {
                    let next = page.durable.queued.remove(0);
                    page.persist();
                    page.start_question(next.question, None, cx);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn edit_queue_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.durable.queued.len() {
            return;
        }
        let item = self.durable.queued.remove(index);
        self.question
            .update(cx, |input, cx| input.set_text(item.question, cx));
        self.persist();
        cx.notify();
    }

    fn remove_queue_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.durable.queued.len() {
            self.durable.queued.remove(index);
            self.persist();
            cx.notify();
        }
    }

    fn move_queue_item(&mut self, index: usize, offset: isize, cx: &mut Context<Self>) {
        let destination = index as isize + offset;
        if index < self.durable.queued.len()
            && destination >= 0
            && destination < self.durable.queued.len() as isize
        {
            self.durable.queued.swap(index, destination as usize);
            self.persist();
            cx.notify();
        }
    }

    /// Live runs first (newest start first), then recorded runs not already live.
    fn run_table(&self, cx: &mut Context<Self>) -> DataTable {
        let (rows, run_ids) = run_rows(&self.live_runs, self.latest.as_ref());
        let page = cx.entity().downgrade();
        DataTable::new("trace-runs-table", run_columns())
            .rows(rows)
            .selected(self.selected_trace_id.clone().map(Into::into))
            .body_height(px(360.0))
            .empty("No runs yet. Live runs appear as they start; recorded runs load from trace history.")
            .on_select(move |trace_id, _, cx| {
                let run_id = run_ids.get(trace_id.as_ref()).cloned().flatten();
                let _ = page.update(cx, |page, cx| {
                    page.select_trace(trace_id.to_string(), run_id, cx)
                });
            })
    }

    /// The selected trace's spans, recorded and live merged by span id, in stream order.
    fn span_values(&self) -> Vec<Value> {
        let mut by_span: BTreeMap<String, Value> = self
            .spans
            .iter()
            .flat_map(|spans| &spans.rows)
            .map(|row| Value::Object(row.clone()))
            .map(|value| (span_id_from_value(&value), value))
            .filter(|(id, _)| !id.is_empty())
            .collect();
        if let Some(trace_id) = &self.selected_trace_id
            && let Some(run) = self.live_runs.get(trace_id)
        {
            for (span_id, event) in &run.spans {
                by_span.insert(span_id.clone(), event.clone());
            }
        }
        ordered_span_values(by_span.into_values().collect())
    }

    fn span_table(&self, spans: &[Value], cx: &mut Context<Self>) -> DataTable {
        let page = cx.entity().downgrade();
        DataTable::new("trace-spans-table", span_columns())
            .rows(spans.iter().filter_map(span_row).collect::<Vec<_>>())
            .selected(self.selected_span_id.clone().map(Into::into))
            .body_height(px(360.0))
            .empty("Select a run to inspect its live or recorded spans.")
            .on_select(move |span_id, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    page.selected_span_id = Some(span_id.to_string());
                    cx.notify();
                });
            })
    }

    fn render_git_commits(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.selected_run_id.is_none() {
            return div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child("Select a run to load its governed Git evidence.")
                .into_any_element();
        }
        if self.git_commits.is_empty() {
            return div()
                .text_size(px(12.0))
                .text_color(theme.text_muted)
                .child("No Git commit evidence is recorded for this run.")
                .into_any_element();
        }
        let can_open = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|chat| chat.cwd.as_ref())
            .is_some();
        div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .children(self.git_commits.iter().enumerate().map(|(index, commit)| {
                let sha = commit.sha.clone();
                let phase = commit.phase_boundary.clone();
                let open_commit = GitHistoryCommit {
                    sha: sha.clone(),
                    parent_shas: Vec::new(),
                    subject: format!("Trace commit {}", short_id(&sha)),
                    author_name: String::new(),
                    author_email: String::new(),
                    authored_at: String::new(),
                    refs: Vec::new(),
                };
                div()
                    .id(("trace-git-commit", index))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(theme.border)
                    .when(can_open, |element| {
                        element
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.element_hover))
                            .on_click(cx.listener(move |page, _, _, cx| {
                                cx.emit(TraceExplorerEvent::OpenGitCommit(open_commit.clone()));
                                page.error = None;
                                cx.notify();
                            }))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_family(theme.font_mono.clone())
                                    .child(short_id(&sha)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.text_muted)
                                    .child(format!("Governed {phase} checkpoint")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(if can_open {
                                theme.accent
                            } else {
                                theme.text_muted
                            })
                            .child(if can_open {
                                "Open commit in active workspace"
                            } else {
                                "Choose a workspace conversation to open"
                            }),
                    )
            }))
            .into_any_element()
    }

    fn activate_citation(
        &mut self,
        citation: Citation,
        context_trace_id: Option<String>,
        context_run_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match citation.kind {
            CitationKind::Trace => self.select_trace(citation.id, context_run_id, cx),
            CitationKind::Run => {
                if let Some(trace_id) = context_trace_id {
                    self.select_trace(trace_id, Some(citation.id), cx);
                } else {
                    self.selected_run_id = Some(citation.id);
                    cx.notify();
                }
            }
            CitationKind::Span => {
                if let Some(trace_id) = context_trace_id
                    && self.selected_trace_id.as_deref() != Some(trace_id.as_str())
                {
                    self.select_trace(trace_id, context_run_id, cx);
                }
                self.selected_span_id = Some(citation.id);
                cx.notify();
            }
        }
    }

    fn render_chat(
        &mut self,
        theme: &Theme,
        resources: &ResourceSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_saved_delivery = self.durable.pending.is_some() && !self.asking;
        let effective_skill_selection_mode = self
            .skill_selection
            .as_ref()
            .map(|selection| selection.mode)
            .unwrap_or(self.skill_selection_mode);
        let routing_label = match self.skill_selection.as_ref() {
            Some(SkillSelectionNotice {
                status,
                selected_name: Some(name),
                ..
            }) if status == "loaded" => format!("Using: {name} · trusted guidance for this turn"),
            Some(SkillSelectionNotice {
                status,
                selected_name: Some(name),
                ..
            }) if status == "recommended" => format!("Suggested: {name} · trusted playbook"),
            Some(SkillSelectionNotice { status, .. }) if status == "selection_failed" => {
                "Playbook suggestion unavailable · normal chat continues".to_owned()
            }
            Some(SkillSelectionNotice { status, .. }) if status == "abstained" => {
                "No playbook used".to_owned()
            }
            Some(SkillSelectionNotice { status, .. }) if status == "off" => {
                "Playbook routing off".to_owned()
            }
            _ if effective_skill_selection_mode == SkillSelectionMode::Off => {
                "Playbook routing off".to_owned()
            }
            _ => "Trusted playbook suggestions on".to_owned(),
        };
        let selection_is_loaded = self
            .skill_selection
            .as_ref()
            .is_some_and(|selection| selection.status == "loaded");
        let messages = self
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let retry = message.error.is_some() && self.durable.pending.is_some();
                let citation_chips = message
                    .citations
                    .clone()
                    .into_iter()
                    .enumerate()
                    .map(|(citation_index, citation)| {
                        citation_chip(
                            index,
                            citation_index,
                            citation,
                            message.trace_id.clone(),
                            message.run_id.clone(),
                            theme,
                            cx,
                        )
                    })
                    .collect::<Vec<_>>();
                div()
                    .id(("trace-investigation", index))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(message.question.clone()),
                    )
                    .when_some(message.answer.clone(), |element, answer| {
                        element.child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(20.0))
                                .child(answer),
                        )
                    })
                    .when_some(message.error.clone(), |element, error| {
                        element.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .when(!citation_chips.is_empty(), |element| {
                        element.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(citation_chips),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .when_some(message.run_id.clone(), |element, id| {
                                element.child(format!("run:{}", short_id(&id)))
                            })
                            .when_some(message.trace_id.clone(), |element, id| {
                                element.child(format!("trace:{}", short_id(&id)))
                            })
                            .when(retry, |element| {
                                element.child(
                                    div()
                                        .id(("retry-trace-question", index))
                                        .cursor_pointer()
                                        .text_color(theme.text)
                                        .on_click(
                                            cx.listener(|page, _, _, cx| page.retry_pending(cx)),
                                        )
                                        .child("Retry delivery"),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let queued = self
            .durable
            .queued
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                div()
                    .id(("queued-trace-question", index))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(div().flex_1().min_w_0().child(item.question))
                    .child(queue_button(
                        "↑",
                        "Move queued question up",
                        index,
                        theme,
                        cx,
                        |page, index, cx| page.move_queue_item(index, -1, cx),
                    ))
                    .child(queue_button(
                        "↓",
                        "Move queued question down",
                        index,
                        theme,
                        cx,
                        |page, index, cx| page.move_queue_item(index, 1, cx),
                    ))
                    .child(queue_button(
                        "Edit",
                        "Edit queued question",
                        index,
                        theme,
                        cx,
                        |page, index, cx| page.edit_queue_item(index, cx),
                    ))
                    .child(queue_button(
                        "Cancel",
                        "Cancel queued question",
                        index,
                        theme,
                        cx,
                        |page, index, cx| page.remove_queue_item(index, cx),
                    ))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .children(messages)
            .when(has_saved_delivery, |element| {
                element.child(
                    div()
                        .id("retry-saved-trace-delivery")
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(theme.warning)
                        .text_size(px(12.0))
                        .cursor_pointer()
                        .on_click(cx.listener(|page, _, _, cx| page.retry_pending(cx)))
                        .child("A saved trace question is waiting for delivery. Retry now →"),
                )
            })
            .when(!queued.is_empty(), |element| {
                element.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(theme.element_hover)
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Shared message queue"),
                        )
                        .children(queued),
                )
            })
            .child(
                div()
                    .id("trace-skill-selection")
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .pb(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .text_size(px(10.0))
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(
                                if selection_is_loaded {
                                    theme.success
                                } else {
                                    theme.solid
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(theme.text_muted)
                                    .child(routing_label),
                            )
                            .child(
                                div()
                                    .id("trace-skill-selection-change")
                                    .role(gpui::Role::Button)
                                    .aria_label("Change Company Skill routing")
                                    .tab_index(if self.asking { -1 } else { 0 })
                                    .text_color(theme.accent)
                                    .when(!self.asking, |element| {
                                        element.cursor_pointer().on_click(cx.listener(
                                            |page, _, _, cx| {
                                                page.show_skill_selection_modes =
                                                    !page.show_skill_selection_modes;
                                                cx.notify();
                                            },
                                        ))
                                    })
                                    .child("Change"),
                            ),
                    )
                    .when(self.show_skill_selection_modes, |element| {
                        element
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.text_faint)
                                    .child("Guidance only — does not grant tools or approvals."),
                            )
                            .child(
                                div().flex().gap(px(6.0)).children(
                                    [
                                        (SkillSelectionMode::Off, "Off"),
                                        (SkillSelectionMode::Recommend, "Suggest"),
                                        (SkillSelectionMode::AutoLoad, "Use when confident"),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .map(
                                        |(index, (mode, label))| {
                                            let selected = self.skill_selection_mode == mode;
                                            div()
                                                .id(("trace-skill-selection-mode", index))
                                                .role(gpui::Role::Button)
                                                .aria_label(label)
                                                .tab_index(if self.asking { -1 } else { 0 })
                                                .px(px(7.0))
                                                .py(px(4.0))
                                                .rounded(px(5.0))
                                                .border_1()
                                                .border_color(if selected {
                                                    theme.solid
                                                } else {
                                                    theme.border
                                                })
                                                .bg(if selected {
                                                    theme.element_active
                                                } else {
                                                    theme.bg
                                                })
                                                .text_size(px(10.0))
                                                .text_color(if selected {
                                                    theme.text
                                                } else {
                                                    theme.text_muted
                                                })
                                                .when(!self.asking, |element| {
                                                    element.cursor_pointer().on_click(cx.listener(
                                                        move |page, _, _, cx| {
                                                            page.set_skill_selection_mode(mode, cx);
                                                        },
                                                    ))
                                                })
                                                .child(label)
                                        },
                                    ),
                                ),
                            )
                    }),
            )
            .child(
                div()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(8.0))
                    .p(px(10.0))
                    .child(self.question.clone()),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(resources.color(theme))
                    .child(resources.label.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(if self.asking {
                                "Investigating with trace and run evidence…"
                            } else if self.durable.thread_id.is_some() {
                                "Follow-ups continue in the same durable AgentChat thread."
                            } else {
                                "Answers cite the selected run and spans."
                            }),
                    )
                    .child(
                        div()
                            .id("trace-question-send")
                            .role(gpui::Role::Button)
                            .aria_label("Ask the trace fleet")
                            .tab_index(0)
                            .px(px(14.0))
                            .py(px(8.0))
                            .rounded(px(7.0))
                            .bg(theme.solid)
                            .text_color(theme.on_solid)
                            .cursor_pointer()
                            .on_key_down(cx.listener(|page, event: &gpui::KeyDownEvent, _, cx| {
                                if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                    cx.stop_propagation();
                                    page.submit_question(cx);
                                }
                            }))
                            .on_click(cx.listener(|page, _, _, cx| page.submit_question(cx)))
                            .child(if self.asking {
                                "Queue"
                            } else {
                                "Ask trace fleet"
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let stream_label = match self.stream_state {
            StreamState::Connecting => "Connecting",
            StreamState::Live => "Live span stream",
            StreamState::Reconnecting => "Reconnecting",
        };
        let live_count = self
            .live_runs
            .values()
            .filter(|run| run.status == "running")
            .count();
        let row_count = self.latest.as_ref().map_or(0, |latest| latest.row_count);
        let history_note = self
            .latest
            .as_ref()
            .map(|latest| {
                format!(
                    "{row_count} recorded · observed {}{}",
                    latest.observed_at,
                    if latest.truncated {
                        " · truncated"
                    } else {
                        ""
                    }
                )
            })
            .unwrap_or_else(|| "Loading recorded traces…".into());
        let resource_summary = self
            .spans
            .as_ref()
            .or(self.latest.as_ref())
            .map(resource_summary)
            .unwrap_or_else(ResourceSummary::empty);
        let resource_color = resource_summary.color(&theme);
        let runs = self.run_table(cx);
        let spans = self.span_values();
        let span_table = self.span_table(&spans, cx);
        let timings: Vec<_> = spans.iter().filter_map(span_timing).collect();
        let untimed = spans.len() - timings.len();
        let timeline = (!timings.is_empty()).then(|| {
            (
                Waterfall::new("trace-span-waterfall", timings)
                    .selected(self.selected_span_id.clone().map(Into::into)),
                untimed,
            )
        });
        let recipes = [
            "Why did the selected run fail?",
            "Show the selected run timeline",
            "Which tools are failing?",
            "Show the slowest runs",
            "Which traces called a model without a tool?",
        ];
        div().flex().flex_col().gap(px(24.0)).w_full()
            .child(div().flex().items_center().justify_between()
                .child(div().flex().flex_col().gap(px(4.0)).child(div().text_size(px(18.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Conversational trace debugger")).child(div().text_size(px(12.0)).text_color(theme.text_muted).child("Live spans, recorded trace tables, and evidence-grounded AgentChat follow-ups.")))
                .child(div().flex().items_center().gap(px(8.0)).text_size(px(12.0)).text_color(if self.stream_state == StreamState::Live { theme.success } else { theme.warning }).child("●").child(format!("{stream_label} · {live_count} running"))))
            .when_some(self.error.clone(), |element, error| element.child(div().p(px(10.0)).rounded(px(7.0)).bg(theme.element_hover).text_size(px(12.0)).text_color(theme.danger).child(error)))
            .child(div().px(px(10.0)).py(px(8.0)).rounded(px(7.0)).bg(theme.element_hover).text_size(px(11.0)).text_color(resource_color).child(resource_summary.label.clone()))
            .child(div().flex().flex_wrap().gap(px(8.0)).children(recipes.into_iter().enumerate().map(|(index, recipe)| {
                let question = recipe.to_owned();
                div().id(("trace-recipe", index)).px(px(10.0)).py(px(6.0)).rounded(px(14.0)).border_1().border_color(theme.border).text_size(px(11.0)).text_color(theme.text_muted).cursor_pointer().hover(|style| style.bg(theme.element_hover)).on_click(cx.listener(move |page, _, _, cx| page.queue_question(question.clone(), cx))).child(recipe)
            })))
            .child(div().flex().flex_col().gap(px(8.0)).child(div().flex().items_center().justify_between().child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Runs")).child(div().text_size(px(11.0)).text_color(theme.text_muted).child(history_note))).child(runs))
            .when_some(timeline, |element, (waterfall, untimed)| element.child(div().flex().flex_col().gap(px(8.0))
                .child(div().flex().items_center().justify_between().child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Span timeline"))
                    .when(untimed > 0, |element| element.child(div().text_size(px(11.0)).text_color(theme.text_muted).child(format!("{untimed} span{} without a start time not drawn", if untimed == 1 { "" } else { "s" })))))
                .child(div().border_1().border_color(theme.border).rounded(px(8.0)).overflow_hidden().child(waterfall))))
            .child(div().flex().flex_col().gap(px(8.0)).child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Span sequence")).child(span_table))
            .child(div().flex().flex_col().gap(px(8.0)).child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Git evidence")).child(self.render_git_commits(&theme, cx)))
            .child(div().flex().flex_col().gap(px(8.0)).child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).child("Ask the trace fleet")).child(self.render_chat(&theme, &resource_summary, cx)))
            .into_any_element()
    }
}

struct InvestigationOutcome {
    thread_id: String,
    answer: String,
    trace_id: Option<String>,
    run_id: Option<String>,
    citations: Vec<Citation>,
    skill_selection: Option<SkillSelectionNotice>,
}

async fn run_investigation(
    client: &zeron_rpc::RpcClient,
    question: &str,
    selected_trace_id: Option<String>,
    selected_run_id: Option<String>,
    skill_selection_mode: SkillSelectionMode,
    mut pending: PendingDelivery,
    durable_path: Option<&Path>,
) -> Result<InvestigationOutcome, String> {
    if let Some(content) = pending.content.clone() {
        return deliver_prepared_investigation(
            client,
            content,
            selected_trace_id,
            selected_run_id,
            skill_selection_mode,
            pending,
            durable_path,
        )
        .await;
    }
    let trace_value = client
        .call(
            methods::QUERY_COMPANY_TRACES,
            json!({
                "statement": investigation_statement(question, selected_trace_id.as_deref()),
                "limit": 100
            }),
        )
        .await
        .map_err(|error| error.to_string())?;
    let trace_result = TraceQueryProjection::parse(trace_value)?;
    let first = trace_result.rows.first();
    let trace_id = selected_trace_id.or_else(|| {
        first
            .map(|row| row_text(row, &["traceId", "trace_id"]))
            .filter(|value| !value.is_empty())
    });
    let run_id = selected_run_id.or_else(|| {
        first
            .map(|row| row_text(row, &["attributes.hsm.run_id", "run_id"]))
            .filter(|value| !value.is_empty())
    });
    let mut evidence = Vec::new();
    if let Some(run_id) = &run_id {
        if let Ok(value) = client
            .call(methods::READ_COMPANY_RUN_STORY, json!({ "runId": run_id }))
            .await
        {
            evidence.push(value);
        }
        let normalized = question.to_ascii_lowercase();
        if (normalized.contains("timeline") || normalized.contains("why"))
            && let Ok(value) = client
                .call(
                    methods::READ_COMPANY_RUN_TIMELINE,
                    json!({ "runId": run_id }),
                )
                .await
        {
            evidence.push(value);
        }
        let ids = question_uuid_tokens(question)
            .into_iter()
            .filter(|id| id != run_id)
            .collect::<Vec<_>>();
        if (normalized.contains("diff") || normalized.contains("compare"))
            && ids.len() >= 2
            && let Ok(value) = client
                .call(
                    methods::READ_COMPANY_RUN_DIFF,
                    json!({ "runId": run_id, "fromFrameId": ids[0], "toFrameId": ids[1] }),
                )
                .await
        {
            evidence.push(value);
        }
        let operation = ["rewind", "fork", "replay"]
            .into_iter()
            .find(|operation| normalized.contains(operation));
        if let (Some(operation), Some(frame_id)) = (operation, ids.last())
            && let Ok(value) = client
                .call(
                    methods::PREVIEW_COMPANY_RUN_OPERATION,
                    json!({ "runId": run_id, "frameId": frame_id, "operation": operation }),
                )
                .await
        {
            evidence.push(value);
        }
    }
    let content = pending.content.clone().unwrap_or_else(|| {
        build_debug_prompt(
            question,
            trace_id.as_deref(),
            run_id.as_deref(),
            &trace_result,
            &evidence,
        )
    });
    pending.allowed_citations = evidence_citations(
        &trace_result,
        &evidence,
        trace_id.as_deref(),
        run_id.as_deref(),
    );
    pending.content = Some(content.clone());
    persist_delivery_progress(durable_path, &pending, None)?;
    deliver_prepared_investigation(
        client,
        content,
        trace_id,
        run_id,
        skill_selection_mode,
        pending,
        durable_path,
    )
    .await
}

async fn deliver_prepared_investigation(
    client: &zeron_rpc::RpcClient,
    content: String,
    trace_id: Option<String>,
    run_id: Option<String>,
    skill_selection_mode: SkillSelectionMode,
    mut pending: PendingDelivery,
    durable_path: Option<&Path>,
) -> Result<InvestigationOutcome, String> {
    let enqueue = client
        .call(
            methods::ENQUEUE_COMPANY_CHAT,
            json!({
                "threadId": pending.thread_id,
                "inputKind": "user",
                "content": content,
                "idempotencyKey": pending.idempotency_key,
            }),
        )
        .await
        .map_err(|error| error.to_string())?;
    let thread_id = enqueue
        .get("threadId")
        .and_then(Value::as_str)
        .ok_or("AgentChat enqueue returned no thread id")?
        .to_owned();
    pending.thread_id = Some(thread_id.clone());
    persist_delivery_progress(durable_path, &pending, Some(thread_id.clone()))?;
    let obtained = client
        .call(
            methods::OBTAIN_COMPANY_CHAT,
            json!({
                "threadId": thread_id,
                "skillSelectionMode": skill_selection_mode.as_str(),
            }),
        )
        .await
        .map_err(|error| error.to_string())?;
    let answer = obtained
        .get("reply")
        .and_then(Value::as_str)
        .ok_or("AgentChat obtain returned no answer")?
        .to_owned();
    let citations = validated_citations(&answer, &pending.allowed_citations);
    Ok(InvestigationOutcome {
        thread_id,
        answer,
        trace_id,
        run_id,
        citations,
        skill_selection: parse_skill_selection_notice(&obtained),
    })
}

fn persist_delivery_progress(
    path: Option<&Path>,
    pending: &PendingDelivery,
    thread_id: Option<String>,
) -> Result<(), String> {
    update_durable_state(path, |state| {
        state.pending = Some(pending.clone());
        if thread_id.is_some() {
            state.thread_id.clone_from(&thread_id);
        }
    })
    .map(|_| ())
}

fn build_debug_prompt(
    question: &str,
    trace_id: Option<&str>,
    run_id: Option<&str>,
    traces: &TraceQueryProjection,
    evidence: &[Value],
) -> String {
    let mut prompt = format!(
        "You are the Company OS trace debugger. Answer the operator's question from the supplied tenant-scoped evidence only. Distinguish observations from hypotheses. Cite evidence inline as [run:<uuid>], [trace:<32-hex>], and [span:<16-hex>]. If evidence is insufficient, say what is missing. Recovery operations are previews only; never claim they executed.\n\nQuestion: {question}\nSelected run: {}\nSelected trace: {}\nTrace rows: {}\nRun evidence: {}",
        run_id.unwrap_or("none"),
        trace_id.unwrap_or("none"),
        serde_json::to_string(&traces.rows).unwrap_or_else(|_| "[]".into()),
        serde_json::to_string(evidence).unwrap_or_else(|_| "[]".into()),
    );
    if prompt.len() > 48_000 {
        let mut boundary = 48_000;
        while boundary > 0 && !prompt.is_char_boundary(boundary) {
            boundary -= 1;
        }
        prompt.truncate(boundary);
    }
    prompt
}

fn question_uuid_tokens(question: &str) -> Vec<String> {
    question
        .split(|character: char| !(character.is_ascii_hexdigit() || character == '-'))
        .filter(|token| token.len() == 36 && uuid::Uuid::parse_str(token).is_ok())
        .map(str::to_owned)
        .collect()
}

fn row_text(row: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| row.get(*key))
        .map(value_text)
        .unwrap_or_default()
}

fn row_number(row: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| row.get(*key)).and_then(|value| {
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|number| number as i64))
    })
}

fn row_decimal(row: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| row.get(*key)).and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResourcePressure {
    Normal,
    Warning,
    Critical,
}

struct ResourceSummary {
    label: String,
    pressure: ResourcePressure,
}

impl ResourceSummary {
    fn empty() -> Self {
        Self {
            label: "Tokens — · Cost — · Context — · Latency —".into(),
            pressure: ResourcePressure::Normal,
        }
    }

    fn color(&self, theme: &Theme) -> gpui::Hsla {
        match self.pressure {
            ResourcePressure::Normal => theme.text_muted,
            ResourcePressure::Warning => theme.warning,
            ResourcePressure::Critical => theme.danger,
        }
    }
}

fn resource_summary(projection: &TraceQueryProjection) -> ResourceSummary {
    let mut tokens = 0_f64;
    let mut saw_tokens = false;
    let mut cost = 0_f64;
    let mut saw_cost = false;
    let mut latency = 0_i64;
    let mut saw_latency = false;
    let mut context_percent: Option<f64> = None;
    for row in &projection.rows {
        let total = row_decimal(row, &["attributes.hsm.usage.total_tokens", "total_tokens"])
            .or_else(|| {
                let input = row_decimal(
                    row,
                    &["attributes.gen_ai.usage.input_tokens", "prompt_tokens"],
                );
                let output = row_decimal(
                    row,
                    &["attributes.gen_ai.usage.output_tokens", "completion_tokens"],
                );
                (input.is_some() || output.is_some())
                    .then_some(input.unwrap_or_default() + output.unwrap_or_default())
            });
        if let Some(value) = total {
            tokens += value;
            saw_tokens = true;
        }
        if let Some(value) = row_decimal(row, &["attributes.hsm.usage.cost_usd", "cost_usd"]) {
            cost += value;
            saw_cost = true;
        }
        if let Some(value) = row_number(row, &["durationInNanos", "duration_in_nanos"]) {
            latency = latency.max(value);
            saw_latency = true;
        }
        let window = row_decimal(
            row,
            &[
                "attributes.hsm.context.window_tokens",
                "context_window_tokens",
            ],
        );
        let used = row_decimal(
            row,
            &["attributes.gen_ai.usage.input_tokens", "prompt_tokens"],
        );
        if let (Some(window), Some(used)) = (window, used)
            && window > 0.0
        {
            let percentage = (used / window * 100.0).clamp(0.0, 100.0);
            context_percent =
                Some(context_percent.map_or(percentage, |current| current.max(percentage)));
        }
    }
    let pressure = match context_percent {
        Some(value) if value >= 90.0 => ResourcePressure::Critical,
        Some(value) if value >= 75.0 => ResourcePressure::Warning,
        _ => ResourcePressure::Normal,
    };
    let warning = match pressure {
        ResourcePressure::Normal => "",
        ResourcePressure::Warning => " · Context nearing limit",
        ResourcePressure::Critical => " · Context limit critical",
    };
    ResourceSummary {
        label: format!(
            "Tokens {} · Cost {} · Context {} · Critical-path latency {}{warning}",
            if saw_tokens {
                format!("{tokens:.0}")
            } else {
                "—".into()
            },
            if saw_cost {
                format!("${cost:.4}")
            } else {
                "—".into()
            },
            context_percent
                .map(|value| format!("{value:.0}%"))
                .unwrap_or_else(|| "—".into()),
            if saw_latency {
                duration_label(Some(latency))
            } else {
                "—".into()
            },
        ),
        pressure,
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn short_id(value: &str) -> String {
    if value.len() <= 12 {
        value.to_owned()
    } else {
        format!("{}…{}", &value[..8], &value[value.len() - 4..])
    }
}

fn duration_label(nanos: Option<i64>) -> String {
    nanos.map_or_else(|| "—".into(), format_nanos)
}

/// How a run or span status reads: done, failed, still going, or unknown.
fn status_tone(status: &str) -> Tone {
    match status.to_ascii_lowercase().as_str() {
        "success" | "completed" | "ok" | "true" => Tone::Success,
        "error" | "failed" | "false" => Tone::Danger,
        "running" | "in_progress" => Tone::Warning,
        _ => Tone::Muted,
    }
}

fn status_cell(status: &str) -> Cell {
    if status.is_empty() {
        Cell::Empty
    } else {
        Cell::tag(status.to_owned(), status_tone(status))
    }
}

fn duration_cell(nanos: Option<i64>) -> Cell {
    nanos.map_or(Cell::Empty, Cell::Duration)
}

fn run_columns() -> [Column; 5] {
    [
        Column::new("source", "Source").width(px(92.0)),
        Column::new("run", "Run").width(px(150.0)).mono(),
        Column::new("agent", "Agent").placeholder("Unnamed agent"),
        Column::new("status", "Status")
            .width(px(116.0))
            .placeholder("unknown"),
        Column::new("duration", "Duration")
            .width(px(96.0))
            .end()
            .placeholder("—"),
    ]
}

fn run_row(
    trace_id: &str,
    run_id: Option<&str>,
    agent: &str,
    status: &str,
    duration: Option<i64>,
    live: bool,
) -> Row {
    let source = if live {
        Cell::tag("● live", Tone::Success).ranked(0.0)
    } else {
        Cell::tag("history", Tone::Muted).ranked(1.0)
    };
    Row::new(
        trace_id.to_owned(),
        [
            source,
            short_id(run_id.unwrap_or(trace_id)).into(),
            (!agent.is_empty()).then(|| agent.to_owned()).into(),
            status_cell(status),
            duration_cell(duration),
        ],
    )
}

/// Runs table rows keyed by trace id, and each trace's run id: live runs first,
/// newest start first, then recorded runs not already shown (each trace once).
fn run_rows(
    live_runs: &BTreeMap<String, LiveRun>,
    latest: Option<&TraceQueryProjection>,
) -> (Vec<Row>, HashMap<String, Option<String>>) {
    let mut rows = Vec::new();
    let mut run_ids = HashMap::<String, Option<String>>::new();
    let mut live = live_runs.values().collect::<Vec<_>>();
    live.sort_by(|left, right| {
        right
            .started_at
            .cmp(&left.started_at)
            .then_with(|| right.trace_id.cmp(&left.trace_id))
    });
    for run in live {
        rows.push(run_row(
            &run.trace_id,
            run.run_id.as_deref(),
            &run.agent_name,
            &run.status,
            run.duration_nanos,
            true,
        ));
        run_ids.insert(run.trace_id.clone(), run.run_id.clone());
    }
    let recorded = latest.iter().flat_map(|latest| &latest.rows);
    for (trace_id, run_id, row) in recorded.filter_map(recorded_run) {
        if run_ids.contains_key(&trace_id) {
            continue;
        }
        rows.push(row);
        run_ids.insert(trace_id, run_id);
    }
    (rows, run_ids)
}

/// A recorded run row: its trace id, run id, and table row; rows without a trace id are skipped.
fn recorded_run(row: &Map<String, Value>) -> Option<(String, Option<String>, Row)> {
    let trace_id = row_text(row, &["traceId", "trace_id"]);
    if trace_id.is_empty() {
        return None;
    }
    let run_id = row_text(row, &["attributes.hsm.run_id", "run_id"]);
    let run_id = (!run_id.is_empty()).then_some(run_id);
    let table_row = run_row(
        &trace_id,
        run_id.as_deref(),
        &row_text(row, &["attributes.gen_ai.agent.name", "agent_name", "name"]),
        &row_text(row, &["attributes.hsm.run_status", "status"]),
        row_number(row, &["durationInNanos", "duration_in_nanos"]),
        false,
    );
    Some((trace_id, run_id, table_row))
}

fn span_id_from_value(event: &Value) -> String {
    event
        .as_object()
        .map(|row| row_text(row, &["spanId", "span_id"]))
        .unwrap_or_default()
}

fn span_operation(row: &Map<String, Value>) -> String {
    row_text(
        row,
        &["operation", "attributes.gen_ai.operation.name", "name"],
    )
}

fn span_tool(row: &Map<String, Value>) -> String {
    row_text(
        row,
        &[
            "toolName",
            "attributes.gen_ai.tool.name",
            "attributes.gen_ai.request.model",
        ],
    )
}

fn span_status(row: &Map<String, Value>) -> String {
    row_text(
        row,
        &[
            "attributes.hsm.tool.success",
            "status",
            "attributes.hsm.error_code",
        ],
    )
}

fn span_columns() -> [Column; 5] {
    [
        Column::new("span", "Span").width(px(92.0)).mono(),
        Column::new("operation", "Operation")
            .width(px(150.0))
            .placeholder("—"),
        Column::new("tool", "Tool / model").placeholder("—"),
        Column::new("status", "Status")
            .width(px(116.0))
            .placeholder("—"),
        Column::new("duration", "Duration")
            .width(px(96.0))
            .end()
            .placeholder("—"),
    ]
}

fn span_row(event: &Value) -> Option<Row> {
    let row = event.as_object()?;
    let span = row_text(row, &["spanId", "span_id"]);
    if span.is_empty() {
        return None;
    }
    let operation = span_operation(row);
    let tool = span_tool(row);
    Some(Row::new(
        span.clone(),
        [
            short_id(&span).into(),
            (!operation.is_empty()).then_some(operation).into(),
            (!tool.is_empty()).then_some(tool).into(),
            status_cell(&span_status(row)),
            duration_cell(row_number(row, &["durationInNanos", "duration_in_nanos"])),
        ],
    ))
}

fn row_time(row: &Map<String, Value>, keys: &[&str]) -> Option<DateTime<Utc>> {
    let text = row_text(row, keys);
    DateTime::parse_from_rfc3339(&text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// A span's place on the timeline: live events carry `startedAt`/`endedAt`,
/// recorded rows `startTime`/`endTime`; a known duration stands in for a
/// missing end. No end and no duration means the span is still running.
fn span_timing(event: &Value) -> Option<WaterfallSpan> {
    let row = event.as_object()?;
    let key = row_text(row, &["spanId", "span_id"]);
    let start = row_time(row, &["startedAt", "startTime", "start_time"])?;
    if key.is_empty() {
        return None;
    }
    let end = row_time(row, &["endedAt", "endTime", "end_time"]).or_else(|| {
        row_number(row, &["durationInNanos", "duration_in_nanos"])
            .map(|nanos| start + chrono::Duration::nanoseconds(nanos))
    });
    let operation = span_operation(row);
    let tool = span_tool(row);
    let label = match (operation.is_empty(), tool.is_empty()) {
        (false, false) => format!("{operation} · {tool}"),
        (false, true) => operation,
        (true, false) => tool,
        (true, true) => short_id(&key),
    };
    Some(WaterfallSpan {
        key: key.into(),
        label: label.into(),
        start,
        end,
        tone: status_tone(&span_status(row)),
    })
}

fn queue_button<F>(
    label: &'static str,
    aria: &'static str,
    index: usize,
    theme: &Theme,
    cx: &mut Context<TraceExplorerPage>,
    handler: F,
) -> AnyElement
where
    F: Fn(&mut TraceExplorerPage, usize, &mut Context<TraceExplorerPage>) + 'static,
{
    div()
        .id((aria, index))
        .role(gpui::Role::Button)
        .aria_label(aria)
        .tab_index(0)
        .cursor_pointer()
        .text_color(theme.text)
        .on_click(cx.listener(move |page, _, _, cx| handler(page, index, cx)))
        .child(label)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn citation_chip(
    message_index: usize,
    citation_index: usize,
    citation: Citation,
    trace_id: Option<String>,
    run_id: Option<String>,
    theme: &Theme,
    cx: &mut Context<TraceExplorerPage>,
) -> AnyElement {
    let label = match citation.kind {
        CitationKind::Run => "run",
        CitationKind::Trace => "trace",
        CitationKind::Span => "span",
    };
    let visible = format!("{label}:{}", short_id(&citation.id));
    let key_citation = citation.clone();
    let key_trace_id = trace_id.clone();
    let key_run_id = run_id.clone();
    div()
        .id(SharedString::from(format!(
            "trace-citation-{message_index}-{citation_index}"
        )))
        .role(gpui::Role::Button)
        .aria_label(format!("Open {label} {}", citation.id))
        .tab_index(0)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(theme.border)
        .text_size(px(10.0))
        .text_color(theme.text_muted)
        .cursor_pointer()
        .hover(|style| style.bg(theme.element_hover).text_color(theme.text))
        .on_key_down(cx.listener(move |page, event: &gpui::KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                page.activate_citation(
                    key_citation.clone(),
                    key_trace_id.clone(),
                    key_run_id.clone(),
                    cx,
                );
            }
        }))
        .on_click(cx.listener(move |page, _, _, cx| {
            page.activate_citation(citation.clone(), trace_id.clone(), run_id.clone(), cx)
        }))
        .child(visible)
        .into_any_element()
}

impl Render for TraceExplorerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_page(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn company_skill_selection_parses_only_the_safe_broker_summary() {
        let selection = parse_skill_selection_notice(&json!({
            "skillSelection": {
                "mode": "auto_load",
                "status": "loaded",
                "advisoryOnly": true,
                "selectedSkill": {
                    "name": "Incident triage",
                    "content": "must-not-cross"
                }
            }
        }))
        .expect("safe broker selection parses");

        assert_eq!(selection.mode, SkillSelectionMode::AutoLoad);
        assert_eq!(selection.status, "loaded");
        assert_eq!(selection.selected_name.as_deref(), Some("Incident triage"));
    }

    #[test]
    fn company_skill_selection_rejects_unknown_modes() {
        assert!(
            parse_skill_selection_notice(&json!({
                "skillSelection": {"mode": "always", "status": "loaded"}
            }))
            .is_none()
        );
    }

    #[test]
    fn questions_compile_to_tenant_safe_single_source_queries() {
        let statement = trace_statement_for_question("Which tools are failing?");
        assert!(statement.starts_with(TRACE_SOURCE));
        assert!(statement.contains("execute_tool"));
        assert!(statement.contains("tool.success"));
        assert!(!statement.contains(';'));
    }

    #[test]
    fn live_span_updates_fold_into_the_same_run() {
        let mut runs = BTreeMap::new();
        reduce_trace_event(
            &mut runs,
            &json!({ "kind": "span_started", "runId": "00000000-0000-4000-8000-000000000002", "traceId": "0123456789abcdef0123456789abcdef", "spanId": "0123456789abcdef", "status": "running" }),
        );
        reduce_trace_event(
            &mut runs,
            &json!({ "kind": "span_ended", "runId": "00000000-0000-4000-8000-000000000002", "traceId": "0123456789abcdef0123456789abcdef", "spanId": "0123456789abcdef", "status": "success", "durationInNanos": 42000000 }),
        );
        let run = runs.get("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(run.status, "running", "a child span cannot settle its run");
        assert_eq!(run.spans.len(), 1);
        assert_eq!(run.spans["0123456789abcdef"]["durationInNanos"], 42000000);
        reduce_trace_event(
            &mut runs,
            &json!({ "kind": "run_ended", "runId": "00000000-0000-4000-8000-000000000002", "traceId": "0123456789abcdef0123456789abcdef", "spanId": "rootrootrootroot", "status": "success", "durationInNanos": 84000000 }),
        );
        assert_eq!(runs["0123456789abcdef0123456789abcdef"].status, "success");
    }

    #[test]
    fn durable_outbox_round_trips_thread_pending_and_queue() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(TRACE_STATE_FILE);
        let state = DurableDebuggerState {
            schema: TRACE_STATE_SCHEMA.into(),
            thread_id: Some("00000000-0000-4000-8000-000000000001".into()),
            pending: Some(PendingDelivery {
                idempotency_key: "retry-key".into(),
                question: "why?".into(),
                thread_id: None,
                content: None,
                allowed_citations: Vec::new(),
            }),
            queued: vec![QueuedQuestion {
                id: "q1".into(),
                question: "timeline?".into(),
            }],
        };
        save_durable_state(Some(&path), &state).unwrap();
        let loaded = load_durable_state(Some(&path));
        assert_eq!(loaded.thread_id, state.thread_id);
        assert_eq!(loaded.pending.unwrap().idempotency_key, "retry-key");
        assert_eq!(loaded.queued[0].question, "timeline?");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn delivery_progress_preserves_questions_queued_during_an_inflight_send() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(TRACE_STATE_FILE);
        let mut state = DurableDebuggerState::default();
        state.queued.push(QueuedQuestion {
            id: "queued-while-sending".into(),
            question: "compare the next two frames".into(),
        });
        save_durable_state(Some(&path), &state).unwrap();
        let pending = PendingDelivery {
            idempotency_key: "retry-key".into(),
            question: "why?".into(),
            thread_id: None,
            content: Some("prepared immutable prompt".into()),
            allowed_citations: Vec::new(),
        };
        persist_delivery_progress(
            Some(&path),
            &pending,
            Some("00000000-0000-4000-8000-000000000001".into()),
        )
        .unwrap();
        let loaded = load_durable_state(Some(&path));
        assert_eq!(loaded.queued.len(), 1);
        assert_eq!(loaded.pending.unwrap().content, pending.content);
    }

    #[test]
    fn selected_trace_scopes_the_investigation_query_to_that_trace() {
        let trace_id = "0123456789abcdef0123456789abcdef";
        let statement = investigation_statement("why did this fail?", Some(trace_id));
        assert_eq!(statement, trace_spans_statement(trace_id));
        assert!(!statement.contains("run_status` = 'error'"));
    }

    #[test]
    fn debug_prompt_truncation_preserves_utf8_boundaries() {
        let projection = TraceQueryProjection {
            schema: "hsm.company_os.trace_query.v1".into(),
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            source: "otel-v1-apm-span-*".into(),
            row_count: 0,
            observed_at: "2026-09-16T00:00:00Z".into(),
            truncated: false,
            columns: Vec::new(),
            rows: Vec::new(),
        };
        let prompt = build_debug_prompt(&"🧭".repeat(20_000), None, None, &projection, &[]);
        assert!(prompt.len() <= 48_000);
        assert!(prompt.is_char_boundary(prompt.len()));
    }

    #[test]
    fn live_spans_are_ordered_by_stream_sequence_not_span_id() {
        let events = vec![
            json!({"spanId":"0000000000000001", "sequence": 9, "startedAt":"2026-09-16T00:00:09Z"}),
            json!({"spanId":"ffffffffffffffff", "sequence": 2, "startedAt":"2026-09-16T00:00:02Z"}),
        ];
        let ordered = ordered_span_values(events)
            .into_iter()
            .map(|event| string_field(&event, "spanId").unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ordered, vec!["ffffffffffffffff", "0000000000000001"]);
    }

    #[test]
    fn answer_citations_are_structured_and_validated() {
        let citations = extract_citations(
            "See [run:11111111-1111-4111-8111-111111111111], [trace:0123456789abcdef0123456789abcdef], and [span:fedcba9876543210]. Ignore [span:not-a-span].",
        );
        assert_eq!(citations.len(), 3);
        assert_eq!(citations[0].kind, CitationKind::Run);
        assert_eq!(citations[1].kind, CitationKind::Trace);
        assert_eq!(citations[2].kind, CitationKind::Span);
        let allowed = vec![citations[1].clone()];
        let validated = validated_citations(
            "Keep [trace:0123456789abcdef0123456789abcdef], drop [span:fedcba9876543210].",
            &allowed,
        );
        assert_eq!(validated, allowed);
    }

    #[test]
    fn trace_git_commit_evidence_uses_only_valid_git_rewind_points() {
        let commits = trace_git_commits(&json!({
            "evidence": {
                "receipts": {
                    "rewind_points": [
                        {
                            "backend": "git",
                            "vcs_commit_id": "0123456789abcdef0123456789abcdef01234567",
                            "phase_boundary": "execute"
                        },
                        {
                            "backend": "git",
                            "vcs_commit_id": "0123456789abcdef0123456789abcdef01234567",
                            "phase_boundary": "gate"
                        },
                        {
                            "backend": "jujutsu",
                            "vcs_commit_id": "fedcba9876543210fedcba9876543210fedcba98",
                            "phase_boundary": "execute"
                        },
                        {
                            "backend": "git",
                            "vcs_commit_id": "not-a-commit",
                            "phase_boundary": "execute"
                        }
                    ]
                }
            }
        }));

        assert_eq!(
            commits,
            vec![TraceGitCommit {
                sha: "0123456789abcdef0123456789abcdef01234567".into(),
                phase_boundary: "execute".into(),
            }],
            "only the immutable Git commit backed by the selected run may navigate to Git History"
        );
    }

    #[test]
    fn resource_pressure_warns_before_context_exhaustion() {
        let mut row = Map::new();
        row.insert("attributes.gen_ai.usage.input_tokens".into(), json!(78_000));
        row.insert(
            "attributes.hsm.context.window_tokens".into(),
            json!(100_000),
        );
        let projection = TraceQueryProjection {
            schema: "hsm.company_os.trace_query.v1".into(),
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            source: "otel-v1-apm-span-*".into(),
            row_count: 1,
            observed_at: "2026-09-16T00:00:00Z".into(),
            truncated: false,
            columns: Vec::new(),
            rows: vec![row],
        };
        assert_eq!(
            resource_summary(&projection).pressure,
            ResourcePressure::Warning
        );
    }

    #[test]
    fn live_span_timing_takes_its_end_from_the_duration() {
        let span = span_timing(&json!({
            "spanId": "0123456789abcdef",
            "operation": "execute_tool",
            "toolName": "git_status",
            "status": "success",
            "startedAt": "2026-09-30T12:00:00Z",
            "durationInNanos": 42_000_000,
        }))
        .expect("a span with a start is drawn");
        assert_eq!(span.label.as_ref(), "execute_tool · git_status");
        assert_eq!(
            span.end.map(|end| (end - span.start).num_milliseconds()),
            Some(42)
        );
        assert_eq!(span.tone, Tone::Success);
    }

    #[test]
    fn recorded_span_timing_reads_nanosecond_timestamps() {
        let span = span_timing(&json!({
            "spanId": "fedcba9876543210",
            "name": "invoke_agent",
            "startTime": "2026-09-30T12:00:00.000000100Z",
            "endTime": "2026-09-30T12:00:01.500000100Z",
            "attributes.hsm.tool.success": false,
        }))
        .expect("recorded spans carry startTime");
        assert_eq!(
            span.end.map(|end| (end - span.start).num_milliseconds()),
            Some(1_500)
        );
        assert_eq!(
            span.tone,
            Tone::Danger,
            "a failed tool call reads as an error"
        );
    }

    #[test]
    fn a_span_without_an_end_is_running_and_one_without_a_start_is_not_drawn() {
        let running = span_timing(&json!({
            "spanId": "0000000000000001",
            "startedAt": "2026-09-30T12:00:00Z",
            "status": "running",
        }))
        .expect("started spans are drawn");
        assert_eq!(running.end, None);
        assert_eq!(
            running.label.as_ref(),
            "00000000…0001",
            "unnamed spans fall back to their short id, as the span table shows it"
        );
        assert!(
            span_timing(&json!({ "spanId": "0000000000000002", "status": "running" })).is_none()
        );
        assert!(
            span_timing(&json!({ "spanId": "0000000000000003", "startedAt": "yesterday" }))
                .is_none()
        );
    }

    #[test]
    fn a_span_row_needs_an_id_and_fills_every_column() {
        let row = span_row(&json!({ "spanId": "0123456789abcdef", "durationInNanos": 5 }))
            .expect("a span with an id is a row");
        assert_eq!(row.key().as_ref(), "0123456789abcdef");
        assert_eq!(row.cells.len(), span_columns().len());
        assert_eq!(row.cells[4], Cell::Duration(5));
        assert!(span_row(&json!({ "name": "no id" })).is_none());
    }

    #[test]
    fn each_trace_is_one_run_row_and_live_runs_come_first() {
        let mut live = BTreeMap::new();
        reduce_trace_event(
            &mut live,
            &json!({ "kind": "run_started", "traceId": "live-trace", "runId": "run-live", "status": "running" }),
        );
        let recorded = |trace: &str, run: &str| {
            let mut row = Map::new();
            row.insert("traceId".into(), json!(trace));
            row.insert("attributes.hsm.run_id".into(), json!(run));
            row
        };
        let latest = TraceQueryProjection {
            schema: "hsm.company_os.trace_query.v1".into(),
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            source: "otel-v1-apm-span-*".into(),
            row_count: 4,
            observed_at: "2026-09-30T00:00:00Z".into(),
            truncated: false,
            columns: Vec::new(),
            rows: vec![
                recorded("old-trace", "run-old"),
                recorded("live-trace", "run-live"),
                recorded("old-trace", "run-old"),
                Map::new(),
            ],
        };
        let (rows, run_ids) = run_rows(&live, Some(&latest));
        let keys: Vec<_> = rows.iter().map(|row| row.key().to_string()).collect();
        assert_eq!(
            keys,
            ["live-trace", "old-trace"],
            "no trace repeats; rows without a trace id are skipped"
        );
        assert_eq!(run_ids.get("old-trace"), Some(&Some("run-old".to_string())));
        assert_eq!(rows[0].cells.len(), run_columns().len());
    }
}
