//! Native Company OS surfaces.
//!
//! These views are intentionally projections.  Goals, tasks, activity and
//! receipts come from the authenticated Company OS adapter; this module never
//! creates a local task database and never writes a workspace path directly.

use std::path::{Component, Path};
use std::rc::Rc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{Local, Utc};
use company_os_viewport::{
    ActivityProjection, CompanyAgentProjection, CompanyAgentsProjection,
    CompanyConnectorAccountProjection, CompanyConnectorProjection, CompanyConnectorsProjection,
    CompanyHomeProjection, CompanySkillsProjection, EvidenceFileProjection, FollowUpProjection,
    MemoryHealthProjection, WorkspaceEditReceiptProjection, WorkspaceFileProjection,
    compact_follow_up_title, project_activity,
};
use gpui::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, Task, Window, div, img,
    prelude::*, px,
};
use zeron_rpc::methods;

use crate::composer::{ComposerInput, ComposerInputEvent};
use crate::markdown::parse_full;
use crate::markdown::render::{RenderOptions, render_tree};
use crate::state::AppState;
use crate::theme::Theme;

/// Events emitted by the Company OS home to the shell. The shell owns the
/// right-pane surface lifecycle; the home only reports which evidence row was
/// selected.
#[derive(Debug, Clone)]
pub enum CompanyHomeEvent {
    OpenEvidence(ActivityProjection),
    OpenAgents,
    OpenSkills,
}

impl gpui::EventEmitter<CompanyHomeEvent> for CompanyHomePage {}

/// Evidence links inside a transcript or an evidence document are routed back
/// through the shell so the destination becomes another right-pane tab.  The
/// shell remains the owner of surface lifetime and active-tab state.
#[derive(Debug, Clone)]
pub enum CompanyEvidenceEvent {
    OpenEvidence(ActivityProjection),
}

/// Build the same sanitized activity shape used by the Company OS timeline for
/// a workspace-relative file selected from Markdown.  It is intentionally a
/// projection, not a new evidence record or a local task mutation.
pub(crate) fn workspace_file_activity(path: &str) -> ActivityProjection {
    project_activity(
        &format!("zeron-file:{path}"),
        "evidence",
        "available",
        None,
        &format!("Workspace file: {path}"),
        Utc::now(),
        None,
        None,
        Some(path),
        None,
    )
}

/// Resolve a Markdown file target to the workspace-relative path expected by
/// the Company OS file broker. base_dir is the current workspace root for a
/// transcript, or the parent directory of the open evidence document.
pub(crate) fn resolve_workspace_link(raw: &str, base_dir: Option<&Path>) -> Option<String> {
    let target = link_path(raw)?;
    let path = Path::new(&target);
    if path.is_absolute() {
        let base = base_dir?.canonicalize().ok().or_else(|| {
            base_dir
                .filter(|base| base.is_absolute())
                .map(Path::to_path_buf)
        })?;
        let relative = path.strip_prefix(base).ok()?;
        return normalize_relative_path(relative);
    }

    let relative = normalize_relative_path(path)?;
    let base = base_dir?;
    if base.is_absolute() {
        Some(relative)
    } else {
        normalize_relative_path(&base.join(relative))
    }
}

/// Convert an existing local file target to a proper file URI. This is the
/// fallback for a valid local path that is outside the governed workspace
/// projection; passing the raw path to NSWorkspace.openURL is what produces
/// macOS error -50.
pub(crate) fn native_file_url(raw: &str, base_dir: Option<&Path>) -> Option<String> {
    let target = link_path(raw)?;
    let path = Path::new(&target);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir?.join(path)
    };
    let path = path.canonicalize().ok()?;
    Some(format!("file://{}", percent_encode_file_path(&path)))
}

/// Only pass genuine URI schemes to the platform opener. A missing or
/// unresolved local path must never be handed to `NSWorkspace.openURL` as a
/// bare string: GPUI turns that into an invalid NSURL and macOS reports
/// `-50`.
pub(crate) fn is_external_url(raw: &str) -> bool {
    let raw = raw.trim();
    let Some(colon) = raw.find(':') else {
        return false;
    };
    let scheme = &raw[..colon];
    !raw.contains('\\')
        && has_uri_scheme(raw)
        && !scheme.eq_ignore_ascii_case("file")
        && !scheme.eq_ignore_ascii_case("zeron-file")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceLocation {
    path: String,
    line: Option<usize>,
    column: Option<usize>,
}

/// Company OS activity rows may identify a source as `path:line` or
/// `path:line:column`. Keep the location metadata for display, but send only
/// the actual path to the workspace-file broker.
fn source_location(raw: &str) -> SourceLocation {
    let raw = raw.trim();
    if let Some((prefix, column)) = raw.rsplit_once(':')
        && let Ok(column) = column.parse::<usize>()
    {
        if let Some((path, line)) = prefix.rsplit_once(':')
            && let Ok(line) = line.parse::<usize>()
        {
            return SourceLocation {
                path: path.to_owned(),
                line: Some(line),
                column: Some(column),
            };
        }
        return SourceLocation {
            path: prefix.to_owned(),
            line: Some(column),
            column: None,
        };
    }
    SourceLocation {
        path: raw.to_owned(),
        line: None,
        column: None,
    }
}

fn link_path(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    let raw = raw.split(['#', '?']).next().unwrap_or(raw);
    let target = if let Some(encoded) = raw.strip_prefix("zeron-file:") {
        percent_decode(encoded)?
    } else if let Some(rest) = raw.strip_prefix("file://") {
        let path = if let Some(path) = rest.strip_prefix('/') {
            format!("/{path}")
        } else if let Some(path) = rest.strip_prefix("localhost/") {
            format!("/{path}")
        } else {
            // A non-local file host is not a workspace path.
            return None;
        };
        percent_decode(&path)?
    } else if has_uri_scheme(raw) {
        return None;
    } else {
        raw.to_owned()
    };
    (!target.is_empty() && !target.contains('\\') && !target.chars().any(char::is_control))
        .then_some(target)
}

fn has_uri_scheme(value: &str) -> bool {
    let Some(colon) = value.find(':') else {
        return false;
    };
    let scheme = &value[..colon];
    !scheme.is_empty()
        && scheme.chars().enumerate().all(|(ix, ch)| {
            if ix == 0 {
                ch.is_ascii_alphabetic()
            } else {
                ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')
            }
        })
}

fn normalize_relative_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn percent_encode_file_path(path: &Path) -> String {
    path.to_string_lossy()
        .bytes()
        .fold(String::new(), |mut out, byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
                out.push(byte as char);
            } else {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
            out
        })
}

/// A read-only Company OS home plus the governed workspace editor.  The home
/// is a cache of server projections only; it is refreshed independently from
/// the local chat/session document.
pub struct CompanyHomePage {
    state: Entity<AppState>,
    home: Option<CompanyHomeProjection>,
    memory: Option<MemoryHealthProjection>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    path_input: Entity<ComposerInput>,
    content_input: Entity<ComposerInput>,
    file: Option<WorkspaceFileProjection>,
    receipt: Option<WorkspaceEditReceiptProjection>,
    load_task: Option<Task<()>>,
    file_task: Option<Task<()>>,
    write_task: Option<Task<()>>,
    refresh_task: Option<Task<()>>,
    workspace_open: bool,
    memory_details_open: bool,
    work_details_open: bool,
    _input_events: Vec<Subscription>,
}

fn user_facing_title(title: &str) -> String {
    let readable = title
        .split_once(": ")
        .map(|(_, readable)| readable)
        .unwrap_or(title)
        .strip_prefix("Company OS recorded ")
        .unwrap_or_else(|| {
            title
                .split_once(": ")
                .map(|(_, readable)| readable)
                .unwrap_or(title)
        });
    let normalized = readable
        .replace('_', " ")
        .replace('-', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = normalized.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn user_facing_state(state: &str) -> &'static str {
    match state.to_ascii_lowercase().as_str() {
        "open" | "active" | "in_progress" => "In progress",
        "cancelled" | "canceled" => "Paused",
        "done" | "completed" | "complete" => "Complete",
        "blocked" => "Needs attention",
        _ => "Queued",
    }
}

fn user_facing_pressure(pressure: &str) -> (&'static str, bool) {
    match pressure.to_ascii_lowercase().as_str() {
        "high" => ("Needs attention", false),
        "elevated" => ("A little busy", false),
        _ => ("All systems normal", true),
    }
}

impl CompanyHomePage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let path_input = cx.new(|cx| ComposerInput::new("workspace-relative path", cx));
        let content_input = cx
            .new(|cx| ComposerInput::new("File contents — writes are governed by Company OS", cx));
        let mut page = Self {
            state,
            home: None,
            memory: None,
            error: None,
            status: None,
            path_input,
            content_input,
            file: None,
            receipt: None,
            load_task: None,
            file_task: None,
            write_task: None,
            refresh_task: None,
            workspace_open: false,
            memory_details_open: false,
            work_details_open: false,
            _input_events: Vec::new(),
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let home = engine
                .client()
                .call(methods::READ_COMPANY_HOME, serde_json::json!({}))
                .await;
            let memory = engine
                .client()
                .call(methods::READ_MEMORY_HEALTH, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                page.home = home
                    .ok()
                    .and_then(|value| serde_json::from_value::<CompanyHomeProjection>(value).ok());
                page.memory = memory
                    .ok()
                    .and_then(|value| serde_json::from_value::<MemoryHealthProjection>(value).ok());
                if page.home.is_none() {
                    page.error = Some("Company OS home is unavailable".into());
                }
                cx.notify();
            })
            .ok();
        }));
        // The watchdog is deliberately bounded and projection-based.  It does
        // not inspect allocator internals or create a second cache authority.
        if self.refresh_task.is_none() {
            let weak = cx.weak_entity();
            self.refresh_task = Some(cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(10))
                        .await;
                    if weak
                        .update(cx, |page: &mut CompanyHomePage, cx| page.load(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn read_file(&mut self, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).text().trim().to_owned();
        if path.is_empty() {
            self.status = Some("Enter a workspace-relative path first".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.status = Some("Reading through the workspace broker…".into());
        self.file_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::READ_WORKSPACE_FILE,
                    serde_json::json!({ "path": path }),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<WorkspaceFileProjection>(value)
                        .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                });
            this.update(cx, |page, cx| {
                match result {
                    Ok(file) => {
                        let editable = file.content.is_some();
                        let content = file.content.clone().unwrap_or_else(|| {
                            "[Binary workspace file — text editing is disabled]".to_owned()
                        });
                        page.path_input
                            .update(cx, |input, cx| input.set_text(file.path.clone(), cx));
                        page.content_input
                            .update(cx, |input, cx| input.set_text(content, cx));
                        page.file = Some(file);
                        page.receipt = None;
                        page.status = Some(if editable {
                            "Loaded via Company OS workspace broker".into()
                        } else {
                            "Loaded via Company OS workspace broker · binary file is read-only"
                                .into()
                        });
                    }
                    Err(error) => page.status = Some(format!("Read failed: {error}").into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn write_file(&mut self, cx: &mut Context<Self>) {
        let path = self.path_input.read(cx).text().trim().to_owned();
        let content = self.content_input.read(cx).text().to_owned();
        if path.is_empty() {
            self.status = Some("Enter a workspace-relative path first".into());
            cx.notify();
            return;
        }
        if self
            .file
            .as_ref()
            .is_some_and(|file| file.path == path && file.content.is_none())
        {
            self.status = Some("This binary workspace file is read-only in the text editor".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.status = Some("Submitting governed workspace edit…".into());
        self.write_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::WRITE_WORKSPACE_FILE,
                    serde_json::json!({ "path": path, "content": content }),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<WorkspaceEditReceiptProjection>(value)
                        .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                });
            this.update(cx, |page, cx| {
                match result {
                    Ok(receipt) => {
                        page.status = Some("Company OS committed the edit".into());
                        page.receipt = Some(receipt);
                    }
                    Err(error) => page.status = Some(format!("Write failed: {error}").into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn accept_follow_up(&mut self, follow_up: FollowUpProjection, cx: &mut Context<Self>) {
        let Some(task_id) = follow_up.task_id.clone() else {
            self.status = Some("This recommendation has no Company OS task link".into());
            cx.notify();
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.status = Some("Recording follow-up in the Company OS ledger…".into());
        self.write_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::ACCEPT_COMPANY_FOLLOW_UP,
                    serde_json::json!({
                        "followUpId": follow_up.follow_up_id,
                        "taskId": task_id,
                        "title": follow_up.title,
                    }),
                )
                .await;
            this.update(cx, |page, cx| {
                page.status = Some(match result {
                    Ok(value) => {
                        let receipt = value
                            .get("receiptId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("recorded");
                        format!("Follow-up recorded · receipt {receipt}").into()
                    }
                    Err(error) => format!("Follow-up failed: {error}").into(),
                });
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn open_evidence(&mut self, activity: ActivityProjection, cx: &mut Context<Self>) {
        if activity.evidence_id.is_some() || activity.source_path.is_some() {
            cx.emit(CompanyHomeEvent::OpenEvidence(activity));
        }
    }

    fn card_header(theme: &Theme, title: &str, subtitle: &str) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(title.to_owned())),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(subtitle.to_owned())),
            )
            .into_any_element()
    }

    fn render_memory(&self, memory: Option<&MemoryHealthProjection>, theme: &Theme) -> AnyElement {
        let Some(memory) = memory else {
            return div()
                .text_size(px(12.0))
                .text_color(theme.text_faint)
                .child("Memory watchdog is waiting for the engine")
                .into_any_element();
        };
        let tone = match memory.pressure.as_str() {
            "high" => theme.danger,
            "elevated" => theme.warning,
            _ => theme.success,
        };
        let measured_bytes = memory
            .process_physical_footprint_bytes
            .or(memory.process_resident_bytes)
            .unwrap_or(memory.resident_bytes);
        let measured_budget = memory.process_budget_bytes.unwrap_or(memory.budget_bytes);
        let measured_peak_bytes = memory
            .process_peak_physical_footprint_bytes
            .or(memory.process_peak_resident_bytes)
            .unwrap_or(measured_bytes);
        let measured_label = if memory.process_physical_footprint_bytes.is_some() {
            "physical footprint"
        } else if memory.process_resident_bytes.is_some() {
            "process resident"
        } else {
            "document resident"
        };
        let measured_peak_label = if memory.process_peak_physical_footprint_bytes.is_some() {
            "physical peak"
        } else if memory.process_peak_resident_bytes.is_some() {
            "resident peak"
        } else {
            "peak"
        };
        let percent = if measured_budget == 0 {
            0
        } else {
            measured_bytes.saturating_mul(100) / measured_budget
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(div().size(px(7.0)).rounded_full().bg(tone))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(tone)
                            .child(SharedString::from(format!(
                                "{} pressure · {}% of process budget ({})",
                                memory.pressure, percent, measured_label
                            ))),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(format!(
                        "{} {} · {} {} · {} warm documents · {} document resident",
                        format_bytes(measured_bytes),
                        measured_label,
                        format_bytes(measured_peak_bytes),
                        measured_peak_label,
                        memory.warm_documents,
                        format_bytes(memory.resident_bytes)
                    ))),
            )
            .when_some(memory.mitigation.clone(), |el, mitigation| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme.text_faint)
                        .child(SharedString::from(mitigation)),
                )
            })
            .into_any_element()
    }

    fn render_activity(
        rows: &[ActivityProjection],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if rows.is_empty() {
            return div()
                .text_size(px(12.0))
                .text_color(theme.text_faint)
                .child("No governed activity yet")
                .into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .children(rows.iter().take(20).map(|row| {
                let openable = row.evidence_id.is_some() || row.source_path.is_some();
                let activity = row.clone();
                let mut item = div()
                    .id(SharedString::from(format!(
                        "company-activity-{}",
                        row.event_id
                    )))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .child(
                        div()
                            .mt(px(4.0))
                            .size(px(6.0))
                            .rounded_full()
                            .bg(theme.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme.text)
                                    .child(SharedString::from(row.summary.clone())),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme.text_faint)
                                    .child(SharedString::from(format!(
                                        "{} · {}",
                                        row.status,
                                        row.occurred_at
                                            .with_timezone(&Local)
                                            .format("%b %-d %H:%M")
                                    ))),
                            ),
                    );
                if openable {
                    item = item
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.glass_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_evidence(activity.clone(), cx)
                        }))
                        .child(
                            crate::icons::icon(crate::icons::DOCUMENT)
                                .size(px(14.0))
                                .flex_none()
                                .text_color(theme.accent),
                        );
                }
                item
            }))
            .into_any_element()
    }
}

impl CompanyHomePage {
    #[allow(dead_code)]
    fn render_legacy(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let home = self.home.clone();
        let memory = self.memory.clone();
        let error = self.error.clone();
        let status = self.status.clone();
        let path = self.path_input.clone();
        let content = self.content_input.clone();
        let receipt = self.receipt.clone();
        let refresh = cx.listener(|this, _, _, cx| this.load(cx));
        let read = cx.listener(|this, _, _, cx| this.read_file(cx));
        let write = cx.listener(|this, _, _, cx| this.write_file(cx));
        let home_body = home
            .as_ref()
            .map(|home| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(Self::card_header(
                                &theme,
                                "Goals and tasks",
                                "Read-only projection of the Company OS ledger",
                            ))
                            .children(home.goals.iter().take(6).map(|goal| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(crate::theme::wash(0.05))
                                    .child(div().size(px(6.0)).rounded_full().bg(theme.accent))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(12.0))
                                            .text_color(theme.text)
                                            .child(SharedString::from(goal.title.clone())),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme.text_muted)
                                            .child(SharedString::from(goal.status.clone())),
                                    )
                            }))
                            .children(home.tasks.iter().take(10).map(|task| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(crate::theme::wash(0.03))
                                    .child(div().size(px(6.0)).rounded_full().bg(theme.success))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(12.0))
                                            .text_color(theme.text)
                                            .child(SharedString::from(task.title.clone())),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme.text_muted)
                                            .child(SharedString::from(task.state.clone())),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(Self::card_header(
                                &theme,
                                "Suggested follow-ups",
                                "Advisory chips; accepting records intent in Company OS",
                            ))
                            .children(home.follow_ups.iter().map(|follow_up| {
                                let follow_up = follow_up.clone();
                                div()
                                    .id(SharedString::from(format!("follow-up-{}", follow_up.follow_up_id)))
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.glass_hover()))
                                    .on_click({
                                        let action_follow_up = follow_up.clone();
                                        cx.listener(move |this, _, _, cx| {
                                            this.accept_follow_up(action_follow_up.clone(), cx)
                                        })
                                    })
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        crate::icons::icon(crate::icons::CHECKLIST)
                                            .size(px(15.0))
                                            .flex_none()
                                            .text_color(theme.accent),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(theme.text)
                                            .child(SharedString::from(compact_follow_up_title(
                                                &follow_up.title,
                                            ))),
                                    )
                                    .child(
                                        crate::icons::icon(crate::icons::ARROW_RIGHT)
                                            .size(px(13.0))
                                            .flex_none()
                                            .text_color(theme.text_muted),
                                    )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(Self::card_header(
                                &theme,
                                "Activity",
                                "Sanitized governance events and evidence — private reasoning is omitted",
                            ))
                            .child(Self::render_activity(&home.activity, &theme, cx)),
                    )
            })
            .unwrap_or_else(|| {
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_faint)
                    .child("Loading Company OS projections…")
            });

        let editor = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(Self::card_header(
                &theme,
                "Workspace file",
                "Reads and writes go through the governed workspace broker",
            ))
            .child(div().h(px(36.0)).child(path))
            .child(
                div()
                    .h(px(220.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(theme.border)
                    .child(content),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("company-read-file")
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(theme.glass_hover())
                            .cursor_pointer()
                            .on_click(read)
                            .text_size(px(11.0))
                            .child("Read through broker"),
                    )
                    .child(
                        div()
                            .id("company-write-file")
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(theme.accent.opacity(0.18))
                            .text_color(theme.accent)
                            .cursor_pointer()
                            .on_click(write)
                            .text_size(px(11.0))
                            .child("Save governed edit"),
                    ),
            )
            .when_some(receipt, |el, receipt| {
                el.child(div().text_size(px(11.0)).text_color(theme.success).child(
                    SharedString::from(format!(
                        "Receipt {} · {} bytes",
                        receipt.receipt_id, receipt.byte_len
                    )),
                ))
            })
            .into_any_element();

        div()
            .id("company-os-home")
            .size_full()
            .overflow_y_scroll()
            .pt(px(Theme::TITLEBAR_HEIGHT + 18.0))
            .pb(px(40.0))
            .px(px(48.0))
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div().flex_1().child(
                                    div()
                                        .text_size(px(22.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.text)
                                        .child("Company OS"),
                                ),
                            )
                            .child(
                                div()
                                    .id("company-refresh")
                                    .px(px(10.0))
                                    .py(px(7.0))
                                    .rounded(px(7.0))
                                    .bg(theme.glass_hover())
                                    .cursor_pointer()
                                    .on_click(refresh)
                                    .text_size(px(11.0))
                                    .child("Refresh"),
                            ),
                    )
                    .when_some(error, |el, error| {
                        el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .p(px(14.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(theme.border)
                            .child(Self::card_header(
                                &theme,
                                "Memory watchdog",
                                "Bounded document residency; the engine remains the authority",
                            ))
                            .child(
                                div()
                                    .mt(px(8.0))
                                    .child(self.render_memory(memory.as_ref(), &theme)),
                            ),
                    )
                    .child(
                        div()
                            .p(px(14.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(theme.border)
                            .child(home_body),
                    )
                    .child(
                        div()
                            .p(px(14.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(theme.border)
                            .child(editor),
                    )
                    .when_some(status, |el, status| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.text_muted)
                                .child(status),
                        )
                    }),
            )
    }
}

impl CompanyHomePage {
    fn render_work_detail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let paper: gpui::Hsla = gpui::rgb(0xdeddda).into();
        let surface: gpui::Hsla = gpui::rgb(0xfafaf7).into();
        let surface_alt: gpui::Hsla = gpui::rgb(0xf3f3ee).into();
        let ink: gpui::Hsla = gpui::rgb(0x1b1b19).into();
        let secondary: gpui::Hsla = gpui::rgb(0x6f706a).into();
        let tertiary: gpui::Hsla = gpui::rgb(0xa0a099).into();
        let border: gpui::Hsla = gpui::rgb(0xe2e1da).into();
        let blue: gpui::Hsla = gpui::rgb(0x536b7a).into();
        let green: gpui::Hsla = gpui::rgb(0x6f8d68).into();
        let orange: gpui::Hsla = gpui::rgb(0xc78452).into();

        let back = cx.listener(|this, _, _, cx| {
            this.work_details_open = false;
            cx.notify();
        });
        let tone_for = |state: &str| match user_facing_state(state) {
            "Complete" => green,
            "Needs attention" => orange,
            _ => blue,
        };

        let mut goal_rows = Vec::new();
        let mut task_rows = Vec::new();
        if let Some(home) = self.home.as_ref() {
            for goal in &home.goals {
                let state = user_facing_state(&goal.status);
                goal_rows.push(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(12.0))
                        .py(px(14.0))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .mt(px(5.0))
                                .size(px(7.0))
                                .rounded_full()
                                .bg(tone_for(&goal.status)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ink)
                                        .child(SharedString::from(user_facing_title(&goal.title))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(secondary)
                                        .child(SharedString::from(state)),
                                ),
                        )
                        .into_any_element(),
                );
            }
            for task in &home.tasks {
                let state = user_facing_state(&task.state);
                let assignment = task
                    .assigned_agent
                    .as_deref()
                    .map(|agent| format!("{state} · {agent}"))
                    .unwrap_or_else(|| format!("{state} · Unassigned"));
                task_rows.push(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(12.0))
                        .py(px(14.0))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .mt(px(5.0))
                                .size(px(7.0))
                                .rounded_full()
                                .bg(tone_for(&task.state)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ink)
                                        .child(SharedString::from(user_facing_title(&task.title))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(secondary)
                                        .child(SharedString::from(assignment)),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        if goal_rows.is_empty() {
            goal_rows.push(
                div()
                    .py(px(18.0))
                    .text_size(px(12.0))
                    .text_color(secondary)
                    .child("No goals are projected yet.")
                    .into_any_element(),
            );
        }
        if task_rows.is_empty() {
            task_rows.push(
                div()
                    .py(px(18.0))
                    .text_size(px(12.0))
                    .text_color(secondary)
                    .child("No tasks are projected yet.")
                    .into_any_element(),
            );
        }

        let goal_count = self.home.as_ref().map(|home| home.goals.len()).unwrap_or(0);
        let task_count = self.home.as_ref().map(|home| home.tasks.len()).unwrap_or(0);
        let section = |label: &'static str, count: usize, rows: Vec<AnyElement>| -> AnyElement {
            div()
                .id(SharedString::from(format!("company-work-{label}-scroll")))
                .flex_1()
                .min_w_0()
                .h(px(540.0))
                .flex()
                .flex_col()
                .p(px(20.0))
                .rounded(px(5.0))
                .bg(surface_alt)
                .border_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .items_end()
                        .justify_between()
                        .pb(px(13.0))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(ink)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(30.0))
                                .font_weight(gpui::FontWeight::LIGHT)
                                .text_color(ink)
                                .child(SharedString::from(count.to_string())),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("company-work-{label}-rows")))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .pr(px(7.0))
                        .children(rows),
                )
                .into_any_element()
        };

        div()
            .id("company-work-detail")
            .size_full()
            .overflow_y_scroll()
            .bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.0))
            .pb(px(34.0))
            .px(px(34.0))
            .child(
                div()
                    .max_w(px(1080.0))
                    .mx_auto()
                    .min_h(px(650.0))
                    .p(px(26.0))
                    .rounded(px(24.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .mb(px(24.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .id("company-work-back")
                                            .cursor_pointer()
                                            .on_click(back)
                                            .text_size(px(10.0))
                                            .text_color(secondary)
                                            .child("← OVERVIEW"),
                                    )
                                    .child(
                                        div()
                                            .mt(px(13.0))
                                            .text_size(px(34.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(ink)
                                            .child("Work in motion"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(tertiary)
                                            .child("Canonical goals and tasks from Company OS"),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded_full()
                                    .bg(surface_alt)
                                    .text_size(px(10.0))
                                    .text_color(secondary)
                                    .child("LIVE PROJECTION"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(12.0))
                            .child(section("Goals", goal_count, goal_rows))
                            .child(section("Tasks", task_count, task_rows)),
                    ),
            )
            .into_any_element()
    }

    fn render_friendly(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.work_details_open {
            return self.render_work_detail(cx);
        }
        let home = self.home.clone();
        let memory = self.memory.clone();
        let error = self.error.clone();
        let status = self.status.clone();
        let path = self.path_input.clone();
        let content = self.content_input.clone();
        let receipt = self.receipt.clone();

        // Warm mineral neutrals keep the dashboard quiet while the data owns
        // the contrast. State colors stay restrained and semantic.
        let paper: gpui::Hsla = gpui::rgb(0xdeddda).into();
        let surface: gpui::Hsla = gpui::rgb(0xfafaf7).into();
        let surface_alt: gpui::Hsla = gpui::rgb(0xf3f3ee).into();
        let ink: gpui::Hsla = gpui::rgb(0x1b1b19).into();
        let secondary: gpui::Hsla = gpui::rgb(0x6f706a).into();
        let tertiary: gpui::Hsla = gpui::rgb(0xa0a099).into();
        let border: gpui::Hsla = gpui::rgb(0xe2e1da).into();
        let blue: gpui::Hsla = gpui::rgb(0x536b7a).into();
        let green: gpui::Hsla = gpui::rgb(0x6f8d68).into();
        let orange: gpui::Hsla = gpui::rgb(0xc78452).into();
        let red: gpui::Hsla = gpui::rgb(0xb9554e).into();

        let refresh = cx.listener(|this, _, _, cx| this.load(cx));
        let open_agents_nav = cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenAgents));
        let open_agents_card = cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenAgents));
        let open_skills_nav = cx.listener(|_, _, _, cx| cx.emit(CompanyHomeEvent::OpenSkills));
        let toggle_workspace = cx.listener(|this, _, _, cx| {
            this.workspace_open = !this.workspace_open;
            cx.notify();
        });
        let toggle_memory = cx.listener(|this, _, _, cx| {
            this.memory_details_open = !this.memory_details_open;
            cx.notify();
        });
        let open_work = cx.listener(|this, _, _, cx| {
            this.work_details_open = true;
            cx.notify();
        });
        let read = cx.listener(|this, _, _, cx| this.read_file(cx));
        let write = cx.listener(|this, _, _, cx| this.write_file(cx));

        let (health_label, health_ok) = memory
            .as_ref()
            .map(|memory| user_facing_pressure(&memory.pressure))
            .unwrap_or(("Checking system health", false));
        let health_tone = if health_ok { green } else { orange };

        let mut work_rows: Vec<AnyElement> = Vec::new();
        if let Some(snapshot) = home.as_ref() {
            for goal in snapshot.goals.iter().take(2) {
                let state = user_facing_state(&goal.status);
                let tone = match state {
                    "Complete" => green,
                    "Needs attention" => orange,
                    _ => blue,
                };
                work_rows.push(
                    div()
                        .id(SharedString::from(format!(
                            "company-home-goal-{}",
                            goal.goal_id
                        )))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(11.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(surface_alt)
                        .child(div().size(px(8.0)).rounded_full().bg(tone))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ink)
                                        .child(SharedString::from(user_facing_title(&goal.title))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(tertiary)
                                        .child(SharedString::from(format!("Goal · {state}"))),
                                ),
                        )
                        .into_any_element(),
                );
            }
            for task in snapshot.tasks.iter().take(3) {
                let state = user_facing_state(&task.state);
                let tone = match state {
                    "Complete" => green,
                    "Needs attention" => orange,
                    _ => blue,
                };
                work_rows.push(
                    div()
                        .id(SharedString::from(format!(
                            "company-home-task-{}",
                            task.task_id
                        )))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(11.0))
                        .py(px(10.0))
                        .rounded(px(12.0))
                        .bg(surface_alt)
                        .child(div().size(px(8.0)).rounded_full().bg(tone))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ink)
                                        .child(SharedString::from(user_facing_title(&task.title))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(tertiary)
                                        .child(SharedString::from(format!("Task · {state}"))),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        if work_rows.is_empty() {
            work_rows.push(
                div()
                    .p(px(13.0))
                    .rounded(px(12.0))
                    .bg(surface_alt)
                    .text_size(px(12.0))
                    .text_color(secondary)
                    .child(if home.is_some() {
                        "You're all caught up."
                    } else {
                        "Loading your work…"
                    })
                    .into_any_element(),
            );
        }

        let mut suggestion_rows: Vec<AnyElement> = Vec::new();
        if let Some(snapshot) = home.as_ref() {
            for follow_up in snapshot.follow_ups.iter().take(3) {
                let action = follow_up.clone();
                suggestion_rows.push(
                    div()
                        .id(SharedString::from(format!(
                            "company-home-follow-up-{}",
                            action.follow_up_id
                        )))
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .px(px(1.0))
                        .py(px(10.0))
                        .border_b_1()
                        .border_color(border)
                        .cursor_pointer()
                        .hover(|style| style.text_color(blue))
                        .on_click({
                            let action = action.clone();
                            cx.listener(move |this, _, _, cx| {
                                this.accept_follow_up(action.clone(), cx)
                            })
                        })
                        .child(
                            crate::icons::icon(crate::icons::CHECKLIST)
                                .size(px(15.0))
                                .flex_none()
                                .text_color(blue),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .text_color(ink)
                                .child(SharedString::from(compact_follow_up_title(&action.title))),
                        )
                        .child(div().text_size(px(20.0)).text_color(tertiary).child("›"))
                        .into_any_element(),
                );
            }
        }
        if suggestion_rows.is_empty() {
            suggestion_rows.push(
                div()
                    .p(px(13.0))
                    .rounded(px(12.0))
                    .bg(surface_alt)
                    .text_size(px(12.0))
                    .text_color(secondary)
                    .child("No suggestions right now.")
                    .into_any_element(),
            );
        }

        let mut activity_rows: Vec<AnyElement> = Vec::new();
        if let Some(snapshot) = home.as_ref() {
            for row in snapshot.activity.iter().take(50) {
                let openable = row.evidence_id.is_some() || row.source_path.is_some();
                let activity = row.clone();
                let mut item = div()
                    .id(SharedString::from(format!(
                        "company-home-activity-{}",
                        row.event_id
                    )))
                    .flex()
                    .items_start()
                    .gap(px(9.0))
                    .px(px(1.0))
                    .py(px(9.0))
                    .border_b_1()
                    .border_color(border)
                    .child(div().mt(px(4.0)).size(px(7.0)).rounded_full().bg(green))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ink)
                                    .child(SharedString::from(user_facing_title(&row.summary))),
                            )
                            .child(div().text_size(px(10.0)).text_color(tertiary).child(
                                SharedString::from(format!(
                                        "{} · {}",
                                        user_facing_state(&row.status),
                                        row.occurred_at
                                            .with_timezone(&Local)
                                            .format("%b %-d, %H:%M")
                                    )),
                            )),
                    );
                if openable {
                    item = item
                        .cursor_pointer()
                        .hover(|style| style.text_color(blue))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_evidence(activity.clone(), cx)
                        }))
                        .child(div().text_size(px(20.0)).text_color(blue).child("›"));
                }
                activity_rows.push(item.into_any_element());
            }
        }
        if activity_rows.is_empty() {
            activity_rows.push(
                div()
                    .p(px(13.0))
                    .rounded(px(12.0))
                    .bg(surface_alt)
                    .text_size(px(12.0))
                    .text_color(secondary)
                    .child("Your recent activity will appear here.")
                    .into_any_element(),
            );
        }

        let (memory_used, memory_budget, warm_documents) = memory
            .as_ref()
            .map(|memory| {
                (
                    memory
                        .process_physical_footprint_bytes
                        .or(memory.process_resident_bytes)
                        .unwrap_or(memory.resident_bytes),
                    memory.process_budget_bytes.unwrap_or(memory.budget_bytes),
                    memory.warm_documents,
                )
            })
            .unwrap_or((0, 0, 0));
        let memory_percent = if memory_budget == 0 {
            0
        } else {
            ((memory_used as f64 / memory_budget as f64) * 100.0)
                .round()
                .clamp(0.0, 999.0) as usize
        };
        let active_memory_ticks = ((memory_percent.min(100) + 4) / 5).min(20);
        let memory_ticks: Vec<AnyElement> = (0..20)
            .map(|index| {
                div()
                    .flex_1()
                    .h(px(if index % 5 == 4 { 32.0 } else { 23.0 }))
                    .border_l_1()
                    .border_color(if index < active_memory_ticks {
                        health_tone
                    } else {
                        border
                    })
                    .into_any_element()
            })
            .collect();

        let health_details = if self.memory_details_open {
            if let Some(memory) = memory.as_ref() {
                div()
                    .mt(px(10.0))
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(border)
                    .text_size(px(10.5))
                    .text_color(secondary)
                    .child(SharedString::from(format!(
                        "{} in use · {} warm documents · checked just now",
                        format_bytes(memory_used),
                        memory.warm_documents
                    )))
                    .into_any_element()
            } else {
                div()
                    .mt(px(10.0))
                    .pt(px(10.0))
                    .border_t_1()
                    .border_color(border)
                    .text_size(px(10.5))
                    .text_color(secondary)
                    .child("Health details will appear when the engine connects.")
                    .into_any_element()
            }
        } else {
            div().into_any_element()
        };

        let workspace_panel =
            if self.workspace_open {
                let close_workspace = cx.listener(|this, _, _, cx| {
                    this.workspace_open = false;
                    cx.notify();
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .p(px(18.0))
                    .rounded(px(18.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(ink)
                                            .child("Edit a workspace file"),
                                    )
                                    .child(div().text_size(px(11.0)).text_color(secondary).child(
                                        "Read and save through the Company OS safety check.",
                                    )),
                            )
                            .child(
                                div()
                                    .id("company-workspace-close")
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(9.0))
                                    .bg(surface_alt)
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(secondary)
                                    .on_click(close_workspace)
                                    .child("Close"),
                            ),
                    )
                    .child(
                        div()
                            .h(px(38.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(border)
                            .bg(surface_alt)
                            .px(px(8.0))
                            .child(path),
                    )
                    .child(
                        div()
                            .h(px(180.0))
                            .rounded(px(10.0))
                            .border_1()
                            .border_color(border)
                            .bg(surface_alt)
                            .px(px(8.0))
                            .child(content),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("company-read-file")
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(10.0))
                                    .bg(surface_alt)
                                    .cursor_pointer()
                                    .on_click(read)
                                    .text_size(px(11.0))
                                    .text_color(ink)
                                    .child("Read file"),
                            )
                            .child(
                                div()
                                    .id("company-write-file")
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(10.0))
                                    .bg(blue)
                                    .cursor_pointer()
                                    .on_click(write)
                                    .text_size(px(11.0))
                                    .text_color(surface)
                                    .child("Save changes"),
                            ),
                    )
                    .when_some(receipt, |el, receipt| {
                        el.child(div().text_size(px(10.5)).text_color(green).child(
                            SharedString::from(format!(
                                "Saved safely · {} bytes",
                                receipt.byte_len
                            )),
                        ))
                    })
                    .when_some(status.clone(), |el, status| {
                        el.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(secondary)
                                .child(status),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .id("company-workspace-open")
                    .flex()
                    .items_center()
                    .justify_between()
                    .p(px(16.0))
                    .rounded(px(18.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(|style| style.bg(gpui::rgb(0xfbfbfb)))
                    .on_click(toggle_workspace)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(ink)
                                    .child("Edit a workspace file"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(secondary)
                                    .child("Open the safe file editor when you need it."),
                            ),
                    )
                    .child(div().text_size(px(24.0)).text_color(blue).child("›"))
                    .into_any_element()
            };

        let error_banner = error.map(|error| {
            div()
                .p(px(11.0))
                .rounded(px(10.0))
                .bg(red.opacity(0.08))
                .text_size(px(11.0))
                .text_color(red)
                .child(error)
                .into_any_element()
        });

        let card_header = |title: &'static str, detail: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(title),
                )
                .child(div().text_size(px(10.0)).text_color(tertiary).child(detail))
        };

        let agent_portraits: Vec<AnyElement> = ROSTER_PRESETS
            .iter()
            .take(5)
            .filter_map(|(name, _, _)| preset_avatar(name))
            .map(|image| {
                div()
                    .w(px(34.0))
                    .h(px(27.0))
                    .flex_none()
                    .child(img(image).size_full().object_fit(gpui::ObjectFit::Contain))
                    .into_any_element()
            })
            .collect();

        let updates_card = div()
            .flex_1()
            .min_w(px(195.0))
            .h(px(292.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(18.0))
            .rounded(px(5.0))
            .bg(surface)
            .border_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(card_header("Recent updates", "Governed activity"))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(surface_alt)
                            .text_size(px(9.0))
                            .text_color(secondary)
                            .child(SharedString::from(
                                home.as_ref()
                                    .map(|snapshot| snapshot.activity.len().to_string())
                                    .unwrap_or_else(|| "—".to_owned()),
                            )),
                    ),
            )
            .child(
                div()
                    .id("company-home-activity-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(5.0))
                    .children(activity_rows),
            );

        let agents_card = div()
            .id("company-home-agents-card")
            .flex_1()
            .min_w(px(195.0))
            .h(px(292.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .p(px(18.0))
            .rounded(px(5.0))
            .bg(gpui::rgb(0xf7f0e5))
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(|style| style.bg(gpui::rgb(0xf3eadc)))
            .on_click(open_agents_card)
            .child(card_header("Your agents", "Governed workforce"))
            .child(
                div()
                    .mt(px(22.0))
                    .flex()
                    .items_end()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(42.0))
                            .font_weight(gpui::FontWeight::LIGHT)
                            .text_color(ink)
                            .child(SharedString::from(ROSTER_PRESETS.len().to_string())),
                    )
                    .child(
                        div()
                            .pb(px(7.0))
                            .text_size(px(9.0))
                            .text_color(secondary)
                            .child("ACTIVE ROLES"),
                    ),
            )
            .child(
                div()
                    .mt_auto()
                    .mb(px(14.0))
                    .flex()
                    .items_end()
                    .gap(px(1.0))
                    .children(agent_portraits),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(px(10.0))
                    .text_color(secondary)
                    .child("Meet the roster")
                    .child(div().text_size(px(18.0)).child("↗")),
            );

        let health_card = div()
            .id("company-memory-details")
            .flex_1()
            .min_w(px(195.0))
            .h(px(292.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .p(px(18.0))
            .rounded(px(5.0))
            .bg(surface_alt)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .on_click(toggle_memory)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(card_header("System memory", "Live workspace load"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(9.0))
                            .text_color(health_tone)
                            .child(div().size(px(5.0)).rounded_full().bg(health_tone))
                            .child(if health_ok { "LIVE" } else { "CHECK" }),
                    ),
            )
            .child(
                div()
                    .mt(px(22.0))
                    .flex()
                    .items_end()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(40.0))
                            .font_weight(gpui::FontWeight::LIGHT)
                            .text_color(ink)
                            .child(if memory.is_some() {
                                SharedString::from(memory_percent.to_string())
                            } else {
                                SharedString::from("—")
                            }),
                    )
                    .child(
                        div()
                            .pb(px(7.0))
                            .text_size(px(10.0))
                            .text_color(secondary)
                            .child("%"),
                    ),
            )
            .child(
                div()
                    .mt(px(2.0))
                    .text_size(px(9.5))
                    .text_color(secondary)
                    .child(if memory.is_some() {
                        SharedString::from(format!(
                            "{} of {} · {} warm",
                            format_bytes(memory_used),
                            format_bytes(memory_budget),
                            warm_documents
                        ))
                    } else {
                        SharedString::from("Connecting to the engine")
                    }),
            )
            .child(
                div()
                    .mt_auto()
                    .h(px(48.0))
                    .flex()
                    .items_end()
                    .gap(px(5.0))
                    .children(memory_ticks),
            )
            .child(health_details);

        let focus_card = div()
            .id("company-home-work-card")
            .flex_1()
            .min_w_0()
            .min_h(px(270.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(20.0))
            .rounded(px(5.0))
            .bg(surface_alt)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(|style| style.bg(gpui::rgb(0xefefe9)))
            .on_click(open_work)
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .child(card_header(
                        "Work in motion",
                        "Goals and tasks moving the company forward",
                    ))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(30.0))
                                    .font_weight(gpui::FontWeight::LIGHT)
                                    .text_color(ink)
                                    .child(SharedString::from(
                                        home.as_ref()
                                            .map(|snapshot| snapshot.tasks.len().to_string())
                                            .unwrap_or_else(|| "—".to_owned()),
                                    )),
                            )
                            .child(
                                div()
                                    .pb(px(4.0))
                                    .text_size(px(9.0))
                                    .text_color(secondary)
                                    .child("TASKS"),
                            ),
                    ),
            )
            .children(work_rows);

        let next_card = div()
            .w(px(245.0))
            .flex_none()
            .min_h(px(270.0))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(20.0))
            .rounded(px(5.0))
            .bg(surface)
            .border_1()
            .border_color(border)
            .child(card_header("Next up", "Recommended governed actions"))
            .children(suggestion_rows);

        let time_label = Local::now().format("%-I:%M %p").to_string();
        let left_rail = div()
            .w(px(282.0))
            .flex_none()
            .min_h(px(640.0))
            .px(px(20.0))
            .py(px(16.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(29.0))
                            .font_weight(gpui::FontWeight::LIGHT)
                            .text_color(ink)
                            .child(SharedString::from(time_label)),
                    )
                    .child(
                        div()
                            .mt(px(7.0))
                            .text_size(px(12.0))
                            .text_color(secondary)
                            .child("Good to see you,"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(secondary)
                            .child("your company is in view."),
                    )
                    .child(
                        div()
                            .mt(px(72.0))
                            .text_size(px(9.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(tertiary)
                            .child("COMPANY / LIVE OPERATIONS"),
                    )
                    .child(
                        div()
                            .id("company-home-overview")
                            .mt(px(17.0))
                            .text_size(px(38.0))
                            .font_weight(gpui::FontWeight::LIGHT)
                            .text_color(ink)
                            .child("Overview"),
                    )
                    .child(
                        div()
                            .mt(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .text_size(px(11.0))
                            .text_color(health_tone)
                            .child(div().size(px(5.0)).rounded_full().bg(health_tone))
                            .child(if health_ok {
                                "All secure"
                            } else {
                                health_label
                            }),
                    )
                    .child(
                        div()
                            .id("company-home-agents")
                            .mt(px(54.0))
                            .cursor_pointer()
                            .hover(|style| style.text_color(ink))
                            .on_click(open_agents_nav)
                            .text_size(px(17.0))
                            .text_color(tertiary)
                            .child("Agents"),
                    )
                    .child(
                        div()
                            .id("company-home-skills")
                            .mt(px(24.0))
                            .cursor_pointer()
                            .hover(|style| style.text_color(ink))
                            .on_click(open_skills_nav)
                            .text_size(px(17.0))
                            .text_color(tertiary.opacity(0.82))
                            .child("Skills"),
                    )
                    .child(
                        div()
                            .mt(px(24.0))
                            .text_size(px(17.0))
                            .text_color(tertiary.opacity(0.7))
                            .child("Goals & tasks"),
                    )
                    .child(
                        div()
                            .mt(px(24.0))
                            .text_size(px(17.0))
                            .text_color(tertiary.opacity(0.45))
                            .child("Evidence"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(9.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(tertiary)
                            .child("GOVERNED WORKSPACE"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(secondary)
                            .child("Source of truth · policy checked"),
                    ),
            );

        div()
            .id("company-os-home")
            .size_full()
            .overflow_y_scroll()
            .bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.0))
            .pb(px(34.0))
            .px(px(34.0))
            .child(
                div()
                    .max_w(px(1240.0))
                    .mx_auto()
                    .min_h(px(690.0))
                    .p(px(18.0))
                    .rounded(px(24.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .flex()
                    .gap(px(18.0))
                    .child(left_rail)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(6.0))
                            .child(
                                div()
                                    .h(px(28.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(7.0))
                                            .text_size(px(9.0))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(tertiary)
                                            .child(
                                                div().size(px(5.0)).rounded_full().bg(health_tone),
                                            )
                                            .child("SYSTEM OVERVIEW"),
                                    )
                                    .child(
                                        div()
                                            .id("company-refresh")
                                            .cursor_pointer()
                                            .on_click(refresh)
                                            .text_size(px(9.0))
                                            .text_color(secondary)
                                            .child("REFRESH  ↻"),
                                    ),
                            )
                            .when_some(error_banner, |el, error| el.child(error))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(10.0))
                                    .child(updates_card)
                                    .child(agents_card)
                                    .child(health_card),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(10.0))
                                    .child(focus_card)
                                    .child(next_card),
                            )
                            .child(workspace_panel)
                            .when_some(status, |el, status| {
                                el.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(secondary)
                                        .child(status),
                                )
                            })
                            .child(
                                div()
                                    .id("company-workspace-shortcut")
                                    .text_size(px(9.0))
                                    .text_color(tertiary)
                                    .child("COMPANY OS · GOVERNED SOURCE OF TRUTH"),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl Render for CompanyHomePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_friendly(cx)
    }
}

/// Governed skill catalog and per-agent assignments. Catalog reads are
/// secret-free projections; assignment changes cross the narrow
/// `skill_refs` agent PATCH and receive the server's updated roster row.
pub struct SkillsPage {
    state: Entity<AppState>,
    skills: Option<CompanySkillsProjection>,
    agents: Option<CompanyAgentsProjection>,
    selected_agent: Option<String>,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    loading: bool,
    saving: bool,
    load_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
}

impl SkillsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            state,
            skills: None,
            agents: None,
            selected_agent: None,
            error: None,
            notice: None,
            loading: false,
            saving: false,
            load_task: None,
            save_task: None,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        let task = cx.spawn(async move |this, cx| {
            let skills = engine
                .client()
                .call(methods::READ_COMPANY_SKILLS, serde_json::json!({}))
                .await;
            let agents = engine
                .client()
                .call(methods::READ_COMPANY_AGENTS, serde_json::json!({}))
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match (skills, agents) {
                    (Ok(skills), Ok(agents)) => {
                        page.skills = serde_json::from_value(skills).ok();
                        page.agents = serde_json::from_value(agents).ok();
                        if page.skills.is_none() || page.agents.is_none() {
                            page.error =
                                Some("Company OS returned an invalid Skills projection".into());
                        } else if page.selected_agent.is_none() {
                            page.selected_agent = page
                                .agents
                                .as_ref()
                                .and_then(|roster| roster.agents.first())
                                .map(|agent| agent.agent_id.clone());
                        }
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        page.error = Some(SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            });
        });
        self.load_task = Some(task);
    }

    fn selected_agent(&self) -> Option<&CompanyAgentProjection> {
        let selected = self.selected_agent.as_deref()?;
        self.agents
            .as_ref()?
            .agents
            .iter()
            .find(|agent| agent.agent_id == selected)
    }

    fn toggle_skill(&mut self, slug: String, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(agent) = self.selected_agent().cloned() else {
            return;
        };
        let mut skill_refs = agent.skill_refs.clone();
        if let Some(index) = skill_refs
            .iter()
            .position(|skill_ref| skill_ref.eq_ignore_ascii_case(&slug))
        {
            skill_refs.remove(index);
        } else {
            skill_refs.push(slug.clone());
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.error = None;
        self.notice = Some("Saving governed skill assignment…".into());
        let agent_id = agent.agent_id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::PATCH_COMPANY_AGENT_SKILLS,
                    serde_json::json!({
                        "agentId": agent_id,
                        "skillRefs": skill_refs,
                    }),
                )
                .await;
            let _ = this.update(cx, |page, cx| {
                page.saving = false;
                match result {
                    Ok(value) => {
                        if let Ok(updated) = serde_json::from_value::<CompanyAgentProjection>(value)
                        {
                            let display_name = updated
                                .title
                                .clone()
                                .unwrap_or_else(|| updated.name.clone());
                            if let Some(roster) = page.agents.as_mut()
                                && let Some(agent) = roster
                                    .agents
                                    .iter_mut()
                                    .find(|agent| agent.agent_id == updated.agent_id)
                            {
                                *agent = updated;
                            }
                            page.notice = Some(SharedString::from(format!(
                                "Skills updated for {display_name}"
                            )));
                        } else {
                            page.error =
                                Some("Company OS returned an invalid agent projection".into());
                            page.notice = None;
                        }
                    }
                    Err(error) => {
                        page.error = Some(SharedString::from(error.to_string()));
                        page.notice = None;
                    }
                }
                cx.notify();
            });
        });
        self.save_task = Some(task);
        cx.notify();
    }

    fn render_agent_row(
        &self,
        agent: &CompanyAgentProjection,
        selected: bool,
        surface: gpui::Hsla,
        surface_alt: gpui::Hsla,
        ink: gpui::Hsla,
        secondary: gpui::Hsla,
        border: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let agent_id = agent.agent_id.clone();
        div()
            .id(SharedString::from(format!(
                "company-skill-agent-{agent_id}"
            )))
            .flex()
            .items_center()
            .gap(px(10.0))
            .p(px(10.0))
            .rounded(px(5.0))
            .bg(if selected { surface_alt } else { surface })
            .border_1()
            .border_color(if selected {
                secondary.opacity(0.35)
            } else {
                border
            })
            .cursor_pointer()
            .hover(|style| style.bg(surface_alt))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected_agent = Some(agent_id.clone());
                this.notice = None;
                cx.notify();
            }))
            .child(avatar_element(&agent.name, 42.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(ink)
                            .child(SharedString::from(
                                agent.title.clone().unwrap_or_else(|| agent.name.clone()),
                            )),
                    )
                    .child(div().text_size(px(9.5)).text_color(secondary).child(
                        SharedString::from(format!("{} assigned", agent.skill_refs.len())),
                    )),
            )
            .into_any_element()
    }
}

impl Render for SkillsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paper: gpui::Hsla = gpui::rgb(0xdeddda).into();
        let surface: gpui::Hsla = gpui::rgb(0xfafaf7).into();
        let surface_alt: gpui::Hsla = gpui::rgb(0xf3f3ee).into();
        let ink: gpui::Hsla = gpui::rgb(0x1b1b19).into();
        let secondary: gpui::Hsla = gpui::rgb(0x6f706a).into();
        let tertiary: gpui::Hsla = gpui::rgb(0xa0a099).into();
        let border: gpui::Hsla = gpui::rgb(0xe2e1da).into();
        let green: gpui::Hsla = gpui::rgb(0x6f8d68).into();

        let refresh = cx.listener(|this, _, _, cx| this.load(cx));
        let selected_id = self.selected_agent.clone();
        let agent_rows: Vec<AnyElement> = self
            .agents
            .as_ref()
            .map(|roster| {
                roster
                    .agents
                    .iter()
                    .map(|agent| {
                        self.render_agent_row(
                            agent,
                            selected_id.as_deref() == Some(agent.agent_id.as_str()),
                            surface,
                            surface_alt,
                            ink,
                            secondary,
                            border,
                            cx,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let selected = self.selected_agent().cloned();
        let skill_rows: Vec<AnyElement> = self
            .skills
            .as_ref()
            .map(|catalog| {
                catalog
                    .skills
                    .iter()
                    .map(|skill| {
                        let assigned = selected.as_ref().is_some_and(|agent| {
                            agent
                                .skill_refs
                                .iter()
                                .any(|skill_ref| skill_ref.eq_ignore_ascii_case(&skill.slug))
                        });
                        let slug = skill.slug.clone();
                        div()
                            .id(SharedString::from(format!(
                                "company-skill-{}",
                                skill.skill_id
                            )))
                            .flex()
                            .items_start()
                            .gap(px(12.0))
                            .p(px(14.0))
                            .border_b_1()
                            .border_color(border)
                            .cursor_pointer()
                            .hover(|style| style.bg(surface_alt))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_skill(slug.clone(), cx)
                            }))
                            .child(
                                div()
                                    .mt(px(2.0))
                                    .size(px(18.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(if assigned { green } else { border })
                                    .bg(if assigned { green } else { surface })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .text_color(surface)
                                    .child(if assigned { "✓" } else { "" }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(ink)
                                                    .child(SharedString::from(skill.name.clone())),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded_full()
                                                    .bg(surface_alt)
                                                    .text_size(px(8.5))
                                                    .text_color(secondary)
                                                    .child(SharedString::from(skill.slug.clone())),
                                            ),
                                    )
                                    .child(div().text_size(px(10.5)).text_color(secondary).child(
                                        SharedString::from(if skill.description.is_empty() {
                                            skill.skill_path.clone()
                                        } else {
                                            skill.description.clone()
                                        }),
                                    ))
                                    .child(div().text_size(px(9.0)).text_color(tertiary).child(
                                        SharedString::from(format!(
                                            "{} · {}",
                                            skill.source, skill.skill_path
                                        )),
                                    )),
                            )
                            .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let selected_name = selected
            .as_ref()
            .map(|agent| agent.title.clone().unwrap_or_else(|| agent.name.clone()))
            .unwrap_or_else(|| "Select an agent".to_owned());
        let catalog_count = self
            .skills
            .as_ref()
            .map(|catalog| catalog.skills.len())
            .unwrap_or(0);

        div()
            .id("company-os-skills")
            .size_full()
            .overflow_y_scroll()
            .bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.0))
            .pb(px(34.0))
            .px(px(34.0))
            .child(
                div()
                    .max_w(px(1080.0))
                    .mx_auto()
                    .min_h(px(680.0))
                    .p(px(26.0))
                    .rounded(px(24.0))
                    .bg(surface)
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .mb(px(22.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .text_size(px(34.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(ink)
                                            .child("Skills"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(secondary)
                                            .child("Manage the company catalog and each agent's governed assignments."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("company-skills-refresh")
                                    .cursor_pointer()
                                    .on_click(refresh)
                                    .text_size(px(9.0))
                                    .text_color(secondary)
                                    .child(if self.loading { "LOADING…" } else { "REFRESH  ↻" }),
                            ),
                    )
                    .when_some(self.error.clone(), |el, error| {
                        el.child(
                            div()
                                .mb(px(12.0))
                                .p(px(10.0))
                                .rounded(px(5.0))
                                .bg(gpui::rgb(0xf8ece9))
                                .text_size(px(10.5))
                                .text_color(gpui::rgb(0xb9554e))
                                .child(error),
                        )
                    })
                    .when_some(self.notice.clone(), |el, notice| {
                        el.child(
                            div()
                                .mb(px(12.0))
                                .text_size(px(10.5))
                                .text_color(green)
                                .child(notice),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(280.0))
                                    .flex_none()
                                    .h(px(570.0))
                                    .flex()
                                    .flex_col()
                                    .p(px(14.0))
                                    .rounded(px(5.0))
                                    .bg(surface_alt)
                                    .border_1()
                                    .border_color(border)
                                    .child(
                                        div()
                                            .mb(px(12.0))
                                            .flex()
                                            .items_end()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(ink)
                                                    .child("Agents"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(9.0))
                                                    .text_color(secondary)
                                                    .child(SharedString::from(
                                                        agent_rows.len().to_string(),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("company-skills-agents-scroll")
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .flex()
                                            .flex_col()
                                            .gap(px(7.0))
                                            .children(agent_rows),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(570.0))
                                    .flex()
                                    .flex_col()
                                    .rounded(px(5.0))
                                    .bg(surface)
                                    .border_1()
                                    .border_color(border)
                                    .child(
                                        div()
                                            .p(px(16.0))
                                            .border_b_1()
                                            .border_color(border)
                                            .flex()
                                            .items_end()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(3.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(gpui::FontWeight::MEDIUM)
                                                            .text_color(ink)
                                                            .child(SharedString::from(selected_name)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(9.5))
                                                            .text_color(secondary)
                                                            .child("Click a skill to assign or remove it"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(9.0))
                                                    .text_color(tertiary)
                                                    .child(SharedString::from(format!(
                                                        "{catalog_count} AVAILABLE"
                                                    ))),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("company-skills-catalog-scroll")
                                            .flex_1()
                                            .min_h_0()
                                            .overflow_y_scroll()
                                            .children(if skill_rows.is_empty() {
                                                vec![div()
                                                    .p(px(18.0))
                                                    .text_size(px(11.0))
                                                    .text_color(secondary)
                                                    .child(if self.loading {
                                                        "Loading the company skill catalog…"
                                                    } else {
                                                        "No imported skills yet. Import a Company OS skill pack to populate this catalog."
                                                    })
                                                    .into_any_element()]
                                            } else {
                                                skill_rows
                                            }),
                                    ),
                            ),
                    ),
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectorFilter {
    All,
    Connected,
    Attention,
}

impl ConnectorFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Connected => "Connected",
            Self::Attention => "Needs attention",
        }
    }
}

fn connector_account_needs_attention(account: &CompanyConnectorAccountProjection) -> bool {
    account.last_error.is_some()
        || account
            .token_refresh_status
            .as_deref()
            .is_some_and(|status| {
                matches!(
                    status.to_ascii_lowercase().as_str(),
                    "needs_reconsent" | "failed" | "expired" | "revoked"
                )
            })
}

fn connector_matches_query(connector: &CompanyConnectorProjection, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    query.is_empty()
        || [
            connector.label.as_str(),
            connector.key.as_str(),
            connector.provider_key.as_str(),
            connector.category.as_str(),
            connector.notes.as_str(),
            connector.native_runtime.as_str(),
        ]
        .iter()
        .any(|value| value.to_ascii_lowercase().contains(&query))
}

fn connector_formats(connector: &CompanyConnectorProjection) -> Vec<&'static str> {
    let runtime = connector.native_runtime.to_ascii_lowercase();
    let mut formats = Vec::new();
    if runtime.contains("mcp") {
        formats.push("MCP");
    }
    if runtime.contains("http") || runtime.contains("api") {
        formats.push("API");
    }
    if runtime.contains("native") {
        formats.push("NATIVE");
    }
    if formats.is_empty() {
        formats.push("TOOL");
    }
    formats
}

/// Searchable connector registry backed by Company OS' connector catalog and
/// redacted linked-account identities. Service discovery follows the compact
/// integrations.sh model; identity, access, and health remain governed facts.
pub struct ConnectorsPage {
    state: Entity<AppState>,
    projection: Option<CompanyConnectorsProjection>,
    selected: Option<String>,
    filter: ConnectorFilter,
    search: Entity<ComposerInput>,
    error: Option<SharedString>,
    loading: bool,
    load_task: Option<Task<()>>,
    _search_events: Subscription,
}

impl ConnectorsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| ComposerInput::new("Search connectors…", cx));
        let search_events = cx.subscribe(&search, |_: &mut Self, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                cx.notify();
            }
        });
        let mut page = Self {
            state,
            projection: None,
            selected: None,
            filter: ConnectorFilter::All,
            search,
            error: None,
            loading: false,
            load_task: None,
            _search_events: search_events,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.loading = true;
        self.error = None;
        let task = cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::READ_COMPANY_CONNECTORS, serde_json::json!({}))
                .await;
            let _ = this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(value) => {
                        page.projection = serde_json::from_value(value).ok();
                        if page.projection.is_none() {
                            page.error =
                                Some("Company OS returned an invalid Connectors projection".into());
                        } else if page.selected.is_none() {
                            page.selected = page
                                .projection
                                .as_ref()
                                .and_then(|projection| projection.connectors.first())
                                .map(|connector| connector.key.clone());
                        }
                    }
                    Err(error) => page.error = Some(SharedString::from(error.to_string())),
                }
                cx.notify();
            });
        });
        self.load_task = Some(task);
    }

    fn filter_chip(
        &self,
        filter: ConnectorFilter,
        ink: gpui::Hsla,
        muted: gpui::Hsla,
        wash: gpui::Hsla,
        border: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.filter == filter;
        div()
            .id(SharedString::from(format!(
                "company-connectors-filter-{}",
                filter.label().to_ascii_lowercase().replace(' ', "-")
            )))
            .px(px(10.0))
            .py(px(6.0))
            .rounded_full()
            .border_1()
            .border_color(if active { muted.opacity(0.4) } else { border })
            .bg(if active {
                wash
            } else {
                gpui::transparent_black()
            })
            .text_size(px(9.5))
            .text_color(if active { ink } else { muted })
            .cursor_pointer()
            .hover(|style| style.bg(wash))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = filter;
                cx.notify();
            }))
            .child(filter.label())
            .into_any_element()
    }
}

impl Render for ConnectorsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let paper: gpui::Hsla = gpui::rgb(0xdeddda).into();
        let surface: gpui::Hsla = gpui::rgb(0xfafaf7).into();
        let wash: gpui::Hsla = gpui::rgb(0xf3f3ee).into();
        let ink: gpui::Hsla = gpui::rgb(0x1b1b19).into();
        let muted: gpui::Hsla = gpui::rgb(0x6f706a).into();
        let faint: gpui::Hsla = gpui::rgb(0xa0a099).into();
        let border: gpui::Hsla = gpui::rgb(0xe2e1da).into();
        let green: gpui::Hsla = gpui::rgb(0x6f8d68).into();
        let amber: gpui::Hsla = gpui::rgb(0xb07b3d).into();
        let red: gpui::Hsla = gpui::rgb(0xb85d52).into();

        let projection = self.projection.clone();
        let accounts = projection
            .as_ref()
            .map(|value| value.accounts.clone())
            .unwrap_or_default();
        let query = self.search.read(cx).text().to_owned();
        let filtered: Vec<CompanyConnectorProjection> = projection
            .as_ref()
            .map(|value| {
                value
                    .connectors
                    .iter()
                    .filter(|connector| connector_matches_query(connector, &query))
                    .filter(|connector| match self.filter {
                        ConnectorFilter::All => true,
                        ConnectorFilter::Connected => connector.linked_accounts > 0,
                        ConnectorFilter::Attention => accounts.iter().any(|account| {
                            account
                                .provider
                                .eq_ignore_ascii_case(&connector.provider_key)
                                && connector_account_needs_attention(account)
                        }),
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let selected = self.selected.as_deref().and_then(|key| {
            projection
                .as_ref()?
                .connectors
                .iter()
                .find(|connector| connector.key == key)
                .cloned()
        });

        let rows: Vec<AnyElement> = filtered
            .iter()
            .map(|connector| {
                let key = connector.key.clone();
                let active = self.selected.as_deref() == Some(connector.key.as_str());
                let attention = accounts.iter().any(|account| {
                    account
                        .provider
                        .eq_ignore_ascii_case(&connector.provider_key)
                        && connector_account_needs_attention(account)
                });
                let (status, color) = if attention {
                    ("ATTENTION", red)
                } else if connector.linked_accounts > 0 {
                    ("CONNECTED", green)
                } else if connector.configured_connectors > 0 {
                    ("CONFIGURED", amber)
                } else {
                    ("AVAILABLE", faint)
                };
                div()
                    .id(SharedString::from(format!("company-connector-{key}")))
                    .flex()
                    .items_center()
                    .gap(px(11.0))
                    .px(px(13.0))
                    .py(px(11.0))
                    .border_b_1()
                    .border_color(border)
                    .bg(if active { wash } else { surface })
                    .cursor_pointer()
                    .hover(|style| style.bg(wash))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(key.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .size(px(30.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(border)
                            .bg(wash)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(ink)
                            .child(SharedString::from(
                                connector.label.chars().next().unwrap_or('?').to_string(),
                            )),
                    )
                    .child(
                        div()
                            .w(px(145.0))
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child(SharedString::from(connector.label.clone())),
                            )
                            .child(
                                div()
                                    .mt(px(2.0))
                                    .text_size(px(8.5))
                                    .text_color(faint)
                                    .child(SharedString::from(connector.provider_key.clone())),
                            ),
                    )
                    .child(div().flex_1().min_w_0().flex().gap(px(4.0)).children(
                        connector_formats(connector).into_iter().map(|format| {
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded_full()
                                .border_1()
                                .border_color(border)
                                .text_size(px(7.5))
                                .text_color(muted)
                                .child(format)
                        }),
                    ))
                    .child(
                        div()
                            .w(px(74.0))
                            .text_size(px(7.8))
                            .text_color(color)
                            .child(status),
                    )
                    .child(
                        div()
                            .w(px(26.0))
                            .text_size(px(9.5))
                            .text_color(muted)
                            .child(SharedString::from(format!(
                                "{} ›",
                                connector.linked_accounts
                            ))),
                    )
                    .into_any_element()
            })
            .collect();

        let detail = connector_detail(
            selected.as_ref(),
            &accounts,
            surface,
            wash,
            ink,
            muted,
            faint,
            border,
            green,
            red,
        );
        let connected = projection
            .as_ref()
            .map(|value| {
                value
                    .connectors
                    .iter()
                    .filter(|item| item.linked_accounts > 0)
                    .count()
            })
            .unwrap_or_default();
        let available = projection
            .as_ref()
            .map(|value| value.connectors.len())
            .unwrap_or_default();
        let sessions = projection
            .as_ref()
            .map(|value| value.active_sessions)
            .unwrap_or_default();
        let triggers = projection
            .as_ref()
            .map(|value| value.active_triggers)
            .unwrap_or_default();
        let refresh = cx.listener(|this, _, _, cx| this.load(cx));

        div()
            .id("company-os-connectors")
            .size_full()
            .overflow_y_scroll()
            .bg(paper)
            .pt(px(Theme::TITLEBAR_HEIGHT + 22.0))
            .pb(px(34.0))
            .px(px(34.0))
            .child(
                div()
                    .max_w(px(1120.0))
                    .mx_auto()
                    .min_h(px(700.0))
                    .p(px(26.0))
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
                                            .text_size(px(34.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(ink)
                                            .child("Connectors"),
                                    )
                                    .child(
                                        div()
                                            .mt(px(5.0))
                                            .text_size(px(11.0))
                                            .text_color(muted)
                                            .child("Services your agents can reach — identities, access, and health stay governed."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("company-connectors-refresh")
                                    .cursor_pointer()
                                    .on_click(refresh)
                                    .text_size(px(9.0))
                                    .text_color(muted)
                                    .child(if self.loading { "LOADING…" } else { "REFRESH  ↻" }),
                            ),
                    )
                    .when_some(self.error.clone(), |el, error| {
                        el.child(
                            div()
                                .mb(px(12.0))
                                .p(px(10.0))
                                .rounded(px(6.0))
                                .bg(red.opacity(0.08))
                                .text_size(px(10.0))
                                .text_color(red)
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(22.0))
                            .mb(px(16.0))
                            .child(connector_stat("CONNECTED", connected, ink, faint))
                            .child(connector_stat("AVAILABLE", available, ink, faint))
                            .child(connector_stat("LIVE SESSIONS", sessions, ink, faint))
                            .child(connector_stat("ACTIVE TRIGGERS", triggers, ink, faint)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .mb(px(11.0))
                            .child(
                                div()
                                    .h(px(36.0))
                                    .w(px(290.0))
                                    .rounded(px(9.0))
                                    .border_1()
                                    .border_color(border)
                                    .bg(wash)
                                    .px(px(7.0))
                                    .child(self.search.clone()),
                            )
                            .child(self.filter_chip(ConnectorFilter::All, ink, muted, wash, border, cx))
                            .child(self.filter_chip(ConnectorFilter::Connected, ink, muted, wash, border, cx))
                            .child(self.filter_chip(ConnectorFilter::Attention, ink, muted, wash, border, cx)),
                    )
                    .child(
                        div()
                            .h(px(500.0))
                            .flex()
                            .rounded(px(12.0))
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("company-connectors-registry-scroll")
                                    .w(px(650.0))
                                    .h_full()
                                    .overflow_y_scroll()
                                    .when(rows.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(10.0))
                                                .text_color(faint)
                                                .child("No connectors match this view."),
                                        )
                                    })
                                    .children(rows),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .border_l_1()
                                    .border_color(border)
                                    .bg(wash.opacity(0.35))
                                    .child(detail),
                            ),
                    ),
            )
    }
}

#[allow(clippy::too_many_arguments)]
fn connector_detail(
    connector: Option<&CompanyConnectorProjection>,
    accounts: &[CompanyConnectorAccountProjection],
    _surface: gpui::Hsla,
    wash: gpui::Hsla,
    ink: gpui::Hsla,
    muted: gpui::Hsla,
    faint: gpui::Hsla,
    border: gpui::Hsla,
    green: gpui::Hsla,
    red: gpui::Hsla,
) -> AnyElement {
    let Some(connector) = connector else {
        return div()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .px(px(20.0))
            .text_size(px(10.0))
            .text_color(faint)
            .child("Select a connector to inspect its governed identities.")
            .into_any_element();
    };
    let linked: Vec<&CompanyConnectorAccountProjection> = accounts
        .iter()
        .filter(|account| {
            account
                .provider
                .eq_ignore_ascii_case(&connector.provider_key)
        })
        .collect();
    let account_rows: Vec<AnyElement> = linked
        .iter()
        .map(|account| {
            let attention = connector_account_needs_attention(account);
            let label = account
                .account_label
                .clone()
                .unwrap_or_else(|| account.account_ref.clone());
            div()
                .py(px(10.0))
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(ink)
                                .child(SharedString::from(label)),
                        )
                        .child(
                            div()
                                .text_size(px(8.0))
                                .text_color(if attention { red } else { green })
                                .child(if attention {
                                    "Needs attention"
                                } else {
                                    "Active"
                                }),
                        ),
                )
                .child(
                    div()
                        .mt(px(4.0))
                        .text_size(px(8.5))
                        .text_color(muted)
                        .child(SharedString::from(format!(
                            "Identity · {}",
                            account.account_ref
                        ))),
                )
                .child(
                    div()
                        .mt(px(3.0))
                        .text_size(px(8.0))
                        .text_color(faint)
                        .child(SharedString::from(if account.scopes.is_empty() {
                            "No scopes reported".to_owned()
                        } else {
                            format!("Scopes · {}", account.scopes.join(" · "))
                        })),
                )
                .into_any_element()
        })
        .collect();
    let trigger_label = if connector.trigger_kinds.is_empty() {
        "—".to_owned()
    } else {
        connector.trigger_kinds.join(" · ")
    };
    div()
        .id("company-connectors-detail-scroll")
        .h_full()
        .overflow_y_scroll()
        .p(px(18.0))
        .child(
            div()
                .text_size(px(20.0))
                .font_weight(gpui::FontWeight::LIGHT)
                .text_color(ink)
                .child(SharedString::from(connector.label.clone())),
        )
        .child(
            div()
                .mt(px(3.0))
                .text_size(px(8.5))
                .text_color(faint)
                .child(SharedString::from(connector.category.clone())),
        )
        .child(
            div()
                .mt(px(12.0))
                .text_size(px(10.0))
                .line_height(px(15.0))
                .text_color(muted)
                .child(SharedString::from(connector.notes.clone())),
        )
        .child(
            div()
                .mt(px(12.0))
                .flex()
                .gap(px(4.0))
                .children(connector_formats(connector).into_iter().map(|format| {
                    div()
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded_full()
                        .bg(wash)
                        .text_size(px(7.5))
                        .text_color(muted)
                        .child(format)
                })),
        )
        .child(
            div()
                .mt(px(14.0))
                .py(px(12.0))
                .border_y_1()
                .border_color(border)
                .flex()
                .flex_wrap()
                .gap(px(16.0))
                .child(connector_fact("AUTH", &connector.auth_mode, ink, faint))
                .child(connector_fact("TOOLS", &connector.catalog_tools.to_string(), ink, faint))
                .child(connector_fact("ACCOUNTS", &connector.linked_accounts.to_string(), ink, faint))
                .child(connector_fact("TRIGGERS", &trigger_label, ink, faint)),
        )
        .child(
            div()
                .mt(px(16.0))
                .text_size(px(8.0))
                .text_color(faint)
                .child("GOVERNED IDENTITIES"),
        )
        .when(account_rows.is_empty(), |el| {
            el.child(
                div()
                    .py(px(14.0))
                    .text_size(px(9.5))
                    .line_height(px(14.0))
                    .text_color(muted)
                    .child("No account linked yet. Authorization stays outside agent prompts and appears here after Company OS records the identity."),
            )
        })
        .children(account_rows)
        .into_any_element()
}

fn connector_fact(
    label: &'static str,
    value: &str,
    ink: gpui::Hsla,
    faint: gpui::Hsla,
) -> AnyElement {
    div()
        .min_w(px(62.0))
        .child(div().text_size(px(7.5)).text_color(faint).child(label))
        .child(
            div()
                .mt(px(3.0))
                .text_size(px(9.5))
                .text_color(ink)
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}

fn connector_stat<T: ToString>(
    label: &'static str,
    value: T,
    ink: gpui::Hsla,
    faint: gpui::Hsla,
) -> AnyElement {
    div()
        .flex()
        .items_baseline()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child(SharedString::from(value.to_string())),
        )
        .child(div().text_size(px(7.5)).text_color(faint).child(label))
        .into_any_element()
}

/// Up to two initials for the deterministic roster avatar. Roster names are
/// `snake_case`/`kebab-case` identifiers, so split on the separator characters
/// rather than whitespace alone.
pub(crate) fn agent_initials(name: &str) -> String {
    let mut initials: String = name
        .split(['_', '-', '.', ' '])
        .filter_map(|segment| segment.chars().find(char::is_ascii_alphanumeric))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if initials.is_empty() {
        initials.push('?');
    }
    initials
}

/// Deterministic avatar hue in `0.0..1.0` (FNV-1a over the roster name), so an
/// agent keeps its color across surfaces and app runs without any stored asset.
pub(crate) fn agent_hue(name: &str) -> f32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (hash % 360) as f32 / 360.0
}

/// The gallery card's one-line persona: the first non-empty briefing line,
/// stripped of leading Markdown markers and bounded for a single card row.
pub(crate) fn briefing_one_liner(briefing: &str) -> Option<String> {
    let line = briefing
        .lines()
        .map(|line| {
            // Markers and whitespace interleave ("> - text"), so strip them
            // as one class rather than one leading run of each.
            line.trim_start_matches(|c: char| {
                matches!(c, '#' | '>' | '-' | '*') || c.is_whitespace()
            })
            .trim_end()
        })
        .find(|line| !line.is_empty())?;
    let mut compact = String::with_capacity(line.len().min(121));
    for (count, character) in line.chars().enumerate() {
        if count == 120 {
            compact.push('…');
            break;
        }
        compact.push(character);
    }
    Some(compact)
}

/// Render the roster's monthly budget (cents) as the dollars text the editor
/// seeds its input with. Whole dollars stay whole ("1200"); fractional cents
/// keep two places ("1200.50").
pub(crate) fn format_budget_dollars(cents: i64) -> String {
    let dollars = cents / 100;
    let remainder = (cents % 100).abs();
    if remainder == 0 {
        format!("{dollars}")
    } else {
        format!("{dollars}.{remainder:02}")
    }
}

/// Parse the editor's dollars text back to cents. Empty means "no budget"
/// (clears the field); anything else must be a non-negative amount with at
/// most two decimal places — fail closed rather than guess.
pub(crate) fn parse_budget_dollars(text: &str) -> Result<Option<i64>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let (whole, fraction) = match text.split_once('.') {
        None => (text, ""),
        Some(parts) => parts,
    };
    let valid_whole = !whole.is_empty() && whole.chars().all(|c| c.is_ascii_digit());
    let valid_fraction = fraction.len() <= 2 && fraction.chars().all(|c| c.is_ascii_digit());
    if !valid_whole || !valid_fraction {
        return Err("budget must be a dollar amount like 1200 or 1200.50".to_owned());
    }
    let whole: i64 = whole
        .parse()
        .map_err(|_| "budget is too large".to_owned())?;
    let mut fraction_cents: i64 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().unwrap_or(0)
    };
    if fraction.len() == 1 {
        fraction_cents *= 10;
    }
    let cents = whole
        .checked_mul(100)
        .and_then(|cents| cents.checked_add(fraction_cents))
        .ok_or_else(|| "budget is too large".to_owned())?;
    if i32::try_from(cents).is_err() {
        return Err("budget is too large".to_owned());
    }
    Ok(Some(cents))
}

/// The workforce gallery plus the governed editor: one card per
/// `company_agents` row; selecting a card opens the editor, whose Save crosses
/// Company OS' admission-checked PATCH route (owner/admin enforced
/// server-side, `company_agent_updated` receipt recorded in the same
/// transaction). The page never mutates local roster state on its own — it
/// re-projects what Company OS returns.
pub struct AgentsPage {
    state: Entity<AppState>,
    agents: Option<CompanyAgentsProjection>,
    error: Option<SharedString>,
    load_task: Option<Task<()>>,
    /// The agent open in the editor (roster id), if any.
    selected: Option<String>,
    title_input: Entity<ComposerInput>,
    briefing_input: Entity<ComposerInput>,
    budget_input: Entity<ComposerInput>,
    /// Status chip choice not yet saved; `None` keeps the server value.
    status_draft: Option<String>,
    /// Reports-to choice not yet saved; outer `None` keeps the server value,
    /// `Some(None)` selects "no manager".
    reports_draft: Option<Option<String>>,
    reports_open: bool,
    saving: bool,
    save_notice: Option<SharedString>,
    save_error: Option<SharedString>,
    save_task: Option<Task<()>>,
    /// The create form is open (mutually exclusive with `selected`).
    creating: bool,
    name_input: Entity<ComposerInput>,
    /// Delete asks twice: the first click arms, the second calls Company OS.
    delete_armed: bool,
}

/// Character art for the built-in roster, embedded in the binary and keyed by
/// roster name (~35 KB each at 256 px). Purely cosmetic — an agent whose name
/// matches gets its portrait; everyone else keeps the generated initials
/// avatar. Uploaded per-agent avatars over blob_artifacts remain the durable
/// follow-up once the server grows an avatar column.
static AGENT_AVATARS: std::sync::LazyLock<
    std::collections::HashMap<&'static str, std::sync::Arc<gpui::Image>>,
> = std::sync::LazyLock::new(|| {
    [
        (
            "agt_builder",
            &include_bytes!("../assets/agents/agt_builder.png")[..],
        ),
        ("berdy", &include_bytes!("../assets/agents/berdy.png")[..]),
        (
            "builder",
            &include_bytes!("../assets/agents/builder.png")[..],
        ),
        (
            "choosey",
            &include_bytes!("../assets/agents/choosey.png")[..],
        ),
        (
            "copycat",
            &include_bytes!("../assets/agents/copycat.png")[..],
        ),
        (
            "generalist",
            &include_bytes!("../assets/agents/generalist.png")[..],
        ),
        (
            "pushback",
            &include_bytes!("../assets/agents/pushback.png")[..],
        ),
    ]
    .into_iter()
    .map(|(name, bytes)| {
        (
            name,
            std::sync::Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                bytes.to_vec(),
            )),
        )
    })
    .collect()
});

pub(crate) fn preset_avatar(name: &str) -> Option<std::sync::Arc<gpui::Image>> {
    AGENT_AVATARS
        .get(name.to_ascii_lowercase().as_str())
        .cloned()
}

/// The roster avatar: the embedded portrait when the name has one, otherwise
/// the deterministic initials disc. Embedded portraits carry transparent
/// product-shot canvases so their crop stays clean on every surface.
fn avatar_element(name: &str, size: f32) -> AnyElement {
    if let Some(image) = preset_avatar(name) {
        return div()
            .size(px(size))
            .flex_none()
            .rounded(px(size * 0.21))
            .overflow_hidden()
            .bg(gpui::hsla(0.0, 0.0, 1.0, 1.0))
            .child(img(image).size_full().object_fit(gpui::ObjectFit::Cover))
            .into_any_element();
    }
    let solid = gpui::hsla(agent_hue(name), 0.5, 0.55, 1.0);
    div()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .bg(solid.opacity(0.2))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_size(px(size * 0.32))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(solid)
                .child(SharedString::from(agent_initials(name))),
        )
        .into_any_element()
}

/// Quick-fill presets for the create form: name, title, persona briefing.
/// Purely local seeds for the inputs — the governed create route remains the
/// only way a row comes to exist. (Server-side templates over
/// `agent_definitions` need an HTTP listing route first.)
const ROSTER_PRESETS: &[(&str, &str, &str)] = &[
    (
        "agt_builder",
        "Agent Builder",
        "Builds your agents with you, then keeps making them better.",
    ),
    (
        "berdy",
        "Hand-off Helper",
        "Helps you with your work, and takes on the work you'd rather hand off.",
    ),
    (
        "builder",
        "Practical Partner",
        "You are Builder, a practical partner for implementing product work. Help the user thoughtfully and directly.",
    ),
    (
        "choosey",
        "Decision Sharpener",
        "Makes choices clearer without making them for you. Use it to stop going in circles.",
    ),
    (
        "copycat",
        "Writing Voice",
        "Helps you write without sounding like it helped you write. Learns your style over time.",
    ),
    (
        "generalist",
        "Flexible Collaborator",
        "You are Generalist, a flexible collaborator for a little of everything. Help the user thoughtfully and directly.",
    ),
    (
        "pushback",
        "Critical Eye",
        "The critical eye you need to make things better. Hand it your draft or add it to a chat.",
    ),
];

/// The visual roster is deliberately narrower than the governed projection.
/// Company OS also returns system principals such as `owner` and `codex`; those
/// remain real rows and remain available to the editor contract, but the
/// character gallery is the seven named presets in this stable order.
fn gallery_agents(roster: &CompanyAgentsProjection) -> Vec<CompanyAgentProjection> {
    ROSTER_PRESETS
        .iter()
        .filter_map(|(preset_name, _, _)| {
            roster
                .agents
                .iter()
                .find(|agent| agent.name.eq_ignore_ascii_case(preset_name))
                .cloned()
        })
        .collect()
}

fn gallery_preset(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    ROSTER_PRESETS
        .iter()
        .copied()
        .find(|(preset_name, _, _)| preset_name.eq_ignore_ascii_case(name))
}

fn gallery_display_name(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "agt_builder" => "Agt. Builder".to_owned(),
        "berdy" => "Berdy".to_owned(),
        "builder" => "Builder".to_owned(),
        "choosey" => "Choosey".to_owned(),
        "copycat" => "Copycat".to_owned(),
        "generalist" => "Generalist".to_owned(),
        "pushback" => "Pushback".to_owned(),
        _ => name.to_owned(),
    }
}

/// The reference gallery uses the product-shot portrait at its native 256:170
/// aspect ratio, without the dark-mode avatar disc or rounded card treatment.
/// The source portraits use transparent PNG canvases so they merge cleanly
/// into the gallery instead of reading as rectangular image tiles.
const GALLERY_CARD_WIDTH: f32 = 208.0;
const GALLERY_CARD_HEIGHT: f32 = 240.0;

fn gallery_avatar_element(name: &str, width: f32) -> AnyElement {
    if let Some(image) = preset_avatar(name) {
        return div()
            .w(px(width))
            .h(px(width * 170.0 / 256.0))
            .flex_none()
            .child(img(image).size_full().object_fit(gpui::ObjectFit::Contain))
            .into_any_element();
    }
    avatar_element(name, width)
}

impl AgentsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| ComposerInput::new("Job title", cx));
        let briefing_input =
            cx.new(|cx| ComposerInput::new("Persona briefing — who is this agent?", cx));
        let budget_input =
            cx.new(|cx| ComposerInput::new("Monthly budget in USD, empty = none", cx));
        let name_input = cx.new(|cx| {
            ComposerInput::new("Immutable name — letters, digits, underscore, hyphen", cx)
        });
        let mut page = Self {
            state,
            agents: None,
            error: None,
            load_task: None,
            selected: None,
            title_input,
            briefing_input,
            budget_input,
            status_draft: None,
            reports_draft: None,
            reports_open: false,
            saving: false,
            save_notice: None,
            save_error: None,
            save_task: None,
            creating: false,
            name_input,
            delete_armed: false,
        };
        page.load(cx);
        page
    }

    fn selected_agent(&self) -> Option<CompanyAgentProjection> {
        let selected = self.selected.as_deref()?;
        self.agents
            .as_ref()?
            .agents
            .iter()
            .find(|agent| agent.agent_id == selected)
            .cloned()
    }

    fn select_agent(&mut self, agent_id: String, cx: &mut Context<Self>) {
        self.selected = Some(agent_id);
        let Some(agent) = self.selected_agent() else {
            self.selected = None;
            return;
        };
        self.title_input.update(cx, |input, cx| {
            input.set_text(agent.title.clone().unwrap_or_default(), cx)
        });
        self.briefing_input.update(cx, |input, cx| {
            input.set_text(agent.briefing.clone().unwrap_or_default(), cx)
        });
        self.budget_input.update(cx, |input, cx| {
            input.set_text(
                agent
                    .budget_monthly_cents
                    .map(format_budget_dollars)
                    .unwrap_or_default(),
                cx,
            )
        });
        self.status_draft = None;
        self.reports_draft = None;
        self.reports_open = false;
        self.save_notice = None;
        self.save_error = None;
        self.creating = false;
        self.delete_armed = false;
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.reports_open = false;
        self.save_notice = None;
        self.save_error = None;
        self.creating = false;
        self.delete_armed = false;
        cx.notify();
    }

    fn open_create(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.creating = true;
        self.delete_armed = false;
        self.save_notice = None;
        self.save_error = None;
        self.name_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.title_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.briefing_input
            .update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    fn apply_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((name, title, briefing)) = ROSTER_PRESETS.get(index).copied() else {
            return;
        };
        self.name_input
            .update(cx, |input, cx| input.set_text(name, cx));
        self.title_input
            .update(cx, |input, cx| input.set_text(title, cx));
        self.briefing_input
            .update(cx, |input, cx| input.set_text(briefing, cx));
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let name = self.name_input.read(cx).text().trim().to_owned();
        if name.is_empty() {
            self.save_error = Some("The agent needs a name.".into());
            cx.notify();
            return;
        }
        let title = self.title_input.read(cx).text().trim().to_owned();
        let briefing = self.briefing_input.read(cx).text().trim_end().to_owned();
        let mut params = serde_json::Map::new();
        params.insert("name".into(), serde_json::Value::String(name));
        if !title.is_empty() {
            params.insert("title".into(), serde_json::Value::String(title));
        }
        if !briefing.trim().is_empty() {
            params.insert("briefing".into(), serde_json::Value::String(briefing));
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.save_error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.save_error = None;
        self.save_notice = None;
        cx.notify();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let reply = engine
                .client()
                .call(
                    methods::CREATE_COMPANY_AGENT,
                    serde_json::Value::Object(params),
                )
                .await;
            this.update(cx, |page, cx| {
                page.saving = false;
                match reply.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<CompanyAgentProjection>(value)
                        .map_err(|error| error.to_string())
                }) {
                    Ok(created) => {
                        let created_id = created.agent_id.clone();
                        if let Some(roster) = page.agents.as_mut() {
                            roster.agents.push(created);
                        }
                        page.creating = false;
                        page.select_agent(created_id, cx);
                        page.save_notice = Some(
                            "Created — Company OS recorded a company_agent_created receipt.".into(),
                        );
                    }
                    Err(error) => {
                        page.save_error = Some(SharedString::from(error));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if !self.delete_armed {
            self.delete_armed = true;
            self.save_error = None;
            self.save_notice = None;
            cx.notify();
            return;
        }
        let Some(agent) = self.selected_agent() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.save_error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.save_error = None;
        self.save_notice = None;
        cx.notify();
        let agent_id = agent.agent_id.clone();
        let agent_name = agent.name.clone();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let reply = engine
                .client()
                .call(
                    methods::DELETE_COMPANY_AGENT,
                    serde_json::json!({ "agentId": agent_id }),
                )
                .await;
            this.update(cx, |page, cx| {
                page.saving = false;
                page.delete_armed = false;
                match reply {
                    Ok(_) => {
                        if let Some(roster) = page.agents.as_mut() {
                            roster.agents.retain(|slot| slot.agent_id != agent_id);
                        }
                        page.selected = None;
                        page.save_notice = Some(SharedString::from(format!(
                            "Deleted {agent_name} — Company OS recorded a company_agent_deleted receipt."
                        )));
                    }
                    Err(error) => {
                        page.save_error = Some(SharedString::from(error.to_string()));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Build the PATCH params from the drafts, containing only fields that
    /// actually differ from the server projection. `agentId` is always
    /// present; an otherwise-empty map means "nothing to save".
    fn pending_patch(
        &self,
        agent: &CompanyAgentProjection,
        cx: &Context<Self>,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        let mut params = serde_json::Map::new();
        params.insert(
            "agentId".into(),
            serde_json::Value::String(agent.agent_id.clone()),
        );
        let title = self.title_input.read(cx).text().trim().to_owned();
        if title != agent.title.clone().unwrap_or_default() {
            params.insert(
                "title".into(),
                if title.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(title)
                },
            );
        }
        let briefing = self.briefing_input.read(cx).text().trim_end().to_owned();
        if briefing != agent.briefing.clone().unwrap_or_default() {
            params.insert(
                "briefing".into(),
                if briefing.trim().is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(briefing)
                },
            );
        }
        let budget = parse_budget_dollars(self.budget_input.read(cx).text())?;
        if budget != agent.budget_monthly_cents {
            params.insert(
                "budgetMonthlyCents".into(),
                budget
                    .map(serde_json::Value::from)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(status) = &self.status_draft
            && *status != agent.status
        {
            params.insert("status".into(), serde_json::Value::String(status.clone()));
        }
        if let Some(manager) = &self.reports_draft
            && *manager != agent.reports_to
        {
            params.insert(
                "reportsTo".into(),
                manager
                    .clone()
                    .map(serde_json::Value::String)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        Ok(params)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(agent) = self.selected_agent() else {
            return;
        };
        let params = match self.pending_patch(&agent, cx) {
            Ok(params) => params,
            Err(error) => {
                self.save_error = Some(SharedString::from(error));
                self.save_notice = None;
                cx.notify();
                return;
            }
        };
        if params.len() == 1 {
            self.save_error = None;
            self.save_notice = Some("No changes to save.".into());
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.save_error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.save_error = None;
        self.save_notice = None;
        cx.notify();
        self.save_task = Some(cx.spawn(async move |this, cx| {
            let reply = engine
                .client()
                .call(
                    methods::PATCH_COMPANY_AGENT,
                    serde_json::Value::Object(params),
                )
                .await;
            this.update(cx, |page, cx| {
                page.saving = false;
                match reply.map_err(|error| error.to_string()).and_then(|value| {
                    serde_json::from_value::<CompanyAgentProjection>(value)
                        .map_err(|error| error.to_string())
                }) {
                    Ok(updated) => {
                        if let Some(roster) = page.agents.as_mut()
                            && let Some(slot) = roster
                                .agents
                                .iter_mut()
                                .find(|slot| slot.agent_id == updated.agent_id)
                        {
                            *slot = updated;
                        }
                        page.status_draft = None;
                        page.reports_draft = None;
                        page.save_notice = Some(
                            "Saved — Company OS recorded a company_agent_updated receipt.".into(),
                        );
                    }
                    Err(error) => {
                        page.save_error = Some(SharedString::from(error));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let agents = engine
                .client()
                .call(methods::READ_COMPANY_AGENTS, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                match agents {
                    Ok(value) => {
                        page.agents = serde_json::from_value::<CompanyAgentsProjection>(value).ok();
                        if page.agents.is_none() {
                            page.error =
                                Some("Company OS returned an unreadable roster projection".into());
                        }
                    }
                    Err(error) => {
                        page.error = Some(
                            format!("Company OS workforce roster is unavailable: {error}").into(),
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn render_card(agent: &CompanyAgentProjection, cx: &mut Context<Self>) -> AnyElement {
        let inactive = agent.status != "active";
        let ink: gpui::Hsla = gpui::rgb(0x252525).into();
        let muted: gpui::Hsla = gpui::rgb(0x5d5d59).into();
        let name = gallery_display_name(&agent.name);
        let persona = agent
            .briefing
            .as_deref()
            .and_then(briefing_one_liner)
            .or_else(|| gallery_preset(&agent.name).map(|(_, _, briefing)| briefing.to_owned()))
            .unwrap_or_else(|| "No briefing yet".to_owned());
        let agent_id = agent.agent_id.clone();
        div()
            .id(SharedString::from(format!(
                "company-agent-{}",
                agent.agent_id
            )))
            .w(px(GALLERY_CARD_WIDTH))
            .h(px(GALLERY_CARD_HEIGHT))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(9.0))
            .cursor_pointer()
            .hover(|style| style.opacity(0.72))
            .on_click(cx.listener(move |this, _, _, cx| this.select_agent(agent_id.clone(), cx)))
            .when(inactive, |el| el.opacity(0.6))
            .child(gallery_avatar_element(&agent.name, GALLERY_CARD_WIDTH))
            .child(
                div()
                    .w_full()
                    .px(px(2.0))
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(ink)
                    .child(SharedString::from(name)),
            )
            .child(
                div()
                    .w_full()
                    .px(px(2.0))
                    .max_h(px(52.0))
                    .overflow_hidden()
                    .line_height(px(16.0))
                    .text_size(px(11.5))
                    .text_color(muted)
                    .child(SharedString::from(persona)),
            )
            .into_any_element()
    }

    fn field_label(theme: &Theme, label: &str) -> AnyElement {
        div()
            .text_size(px(11.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.text_muted)
            .child(SharedString::from(label.to_owned()))
            .into_any_element()
    }

    /// A visible field boundary around a composer input — bare inputs read as
    /// loose text on the glass background (user report from the first spin).
    fn input_well(theme: &Theme, height: f32, input: Entity<ComposerInput>) -> AnyElement {
        div()
            .h(px(height))
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .bg(crate::theme::wash(0.03))
            .px(px(6.0))
            .child(input)
            .into_any_element()
    }

    fn render_editor(
        &mut self,
        agent: &CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let effective_status = self
            .status_draft
            .clone()
            .unwrap_or_else(|| agent.status.clone());
        let effective_manager = self
            .reports_draft
            .clone()
            .unwrap_or_else(|| agent.reports_to.clone());
        let roster: Vec<(String, String)> = self
            .agents
            .as_ref()
            .map(|roster| {
                roster
                    .agents
                    .iter()
                    .filter(|candidate| candidate.agent_id != agent.agent_id)
                    .map(|candidate| (candidate.agent_id.clone(), candidate.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let manager_label = effective_manager
            .as_deref()
            .map(|manager_id| {
                roster
                    .iter()
                    .find(|(id, _)| id == manager_id)
                    .map(|(_, name)| name.clone())
                    .unwrap_or_else(|| manager_id.to_owned())
            })
            .unwrap_or_else(|| "No manager".to_owned());

        let status_chip = |status: &'static str, cx: &mut Context<Self>| {
            let active = effective_status == status;
            div()
                .id(SharedString::from(format!("agent-status-{status}")))
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .text_size(px(11.0))
                .cursor_pointer()
                .bg(if active {
                    theme.accent.opacity(0.18)
                } else {
                    theme.glass_hover()
                })
                .text_color(if active { theme.accent } else { theme.text })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.status_draft = Some(status.to_owned());
                    cx.notify();
                }))
                .child(status)
        };

        let manager_options = self.reports_open.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .mt(px(4.0))
                .p(px(4.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("agent-manager-none")
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .text_size(px(11.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.glass_hover()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reports_draft = Some(None);
                            this.reports_open = false;
                            cx.notify();
                        }))
                        .child("No manager"),
                )
                .children(roster.iter().map(|(candidate_id, candidate_name)| {
                    let candidate_id = candidate_id.clone();
                    div()
                        .id(SharedString::from(format!("agent-manager-{candidate_id}")))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .text_size(px(11.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.glass_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reports_draft = Some(Some(candidate_id.clone()));
                            this.reports_open = false;
                            cx.notify();
                        }))
                        .child(SharedString::from(candidate_name.clone()))
                }))
        });

        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .max_w(px(640.0))
            .child(
                div()
                    .id("company-agents-back")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .hover(|style| style.text_color(theme.text))
                    .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx)))
                    .child("← All agents"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(avatar_element(&agent.name, 72.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(SharedString::from(agent.name.clone())),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.text_muted)
                                    .child(SharedString::from(format!(
                                        "{} · {}",
                                        agent.role,
                                        agent
                                            .adapter_type
                                            .clone()
                                            .unwrap_or_else(|| "no adapter".to_owned())
                                    ))),
                            ),
                    ),
            )
            .child(Self::field_label(&theme, "Title"))
            .child(Self::input_well(&theme, 36.0, self.title_input.clone()))
            .child(Self::field_label(&theme, "Persona briefing"))
            .child(Self::input_well(&theme, 180.0, self.briefing_input.clone()))
            .child(Self::field_label(
                &theme,
                "Monthly budget (USD, empty = none)",
            ))
            .child(div().w(px(220.0)).child(Self::input_well(
                &theme,
                36.0,
                self.budget_input.clone(),
            )))
            .child(Self::field_label(&theme, "Status"))
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(status_chip("active", cx))
                    .child(status_chip("paused", cx)),
            )
            .child(Self::field_label(&theme, "Reports to"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("agent-manager-toggle")
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .w(px(220.0))
                            .bg(theme.glass_hover())
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reports_open = !this.reports_open;
                                cx.notify();
                            }))
                            .child(SharedString::from(manager_label)),
                    )
                    .when_some(manager_options, |el, options| el.child(options)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("company-agent-save")
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(theme.accent.opacity(0.18))
                            .text_color(theme.accent)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                            .child(if self.saving {
                                "Saving…"
                            } else {
                                "Save governed edit"
                            }),
                    )
                    .when_some(self.save_notice.clone(), |el, notice| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.success)
                                .child(notice),
                        )
                    })
                    .when_some(self.save_error.clone(), |el, error| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    }),
            )
            .child(
                div()
                    .mt(px(10.0))
                    .pt(px(12.0))
                    .border_t_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("company-agent-delete")
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(theme
                                .danger
                                .opacity(if self.delete_armed { 0.3 } else { 0.12 }))
                            .text_color(theme.danger)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx)))
                            .child(if self.delete_armed {
                                "Click again to delete permanently"
                            } else {
                                "Delete agent"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.text_faint)
                            .child(
                                "Deleting crosses the governed route; the last active owner or \
                                 admin is refused.",
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_create(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .max_w(px(640.0))
            .child(
                div()
                    .id("company-agents-create-back")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .hover(|style| style.text_color(theme.text))
                    .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx)))
                    .child("← All agents"),
            )
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child("New agent"),
            )
            .child(Self::field_label(&theme, "Start from a preset (optional)"))
            .child(
                div().flex().flex_wrap().gap(px(6.0)).children(
                    ROSTER_PRESETS
                        .iter()
                        .enumerate()
                        .map(|(index, (name, _, _))| {
                            let solid = gpui::hsla(agent_hue(name), 0.5, 0.55, 1.0);
                            div()
                                .id(SharedString::from(format!("agent-preset-{name}")))
                                .pl(px(5.0))
                                .pr(px(10.0))
                                .py(px(4.0))
                                .rounded(px(9.0))
                                .bg(solid.opacity(0.15))
                                .text_color(solid)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.apply_preset(index, cx)),
                                )
                                .when_some(preset_avatar(name), |el, image| {
                                    el.child(
                                        div()
                                            .size(px(22.0))
                                            .flex_none()
                                            .rounded(px(5.0))
                                            .overflow_hidden()
                                            .bg(gpui::hsla(0.0, 0.0, 1.0, 1.0))
                                            .child(
                                                img(image)
                                                    .size_full()
                                                    .object_fit(gpui::ObjectFit::Cover),
                                            ),
                                    )
                                })
                                .child(SharedString::from((*name).to_owned()))
                        }),
                ),
            )
            .child(Self::field_label(&theme, "Name (immutable identifier)"))
            .child(div().w(px(320.0)).child(Self::input_well(
                &theme,
                36.0,
                self.name_input.clone(),
            )))
            .child(Self::field_label(&theme, "Title"))
            .child(Self::input_well(&theme, 36.0, self.title_input.clone()))
            .child(Self::field_label(&theme, "Persona briefing"))
            .child(Self::input_well(&theme, 180.0, self.briefing_input.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("company-agent-create")
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(theme.accent.opacity(0.18))
                            .text_color(theme.accent)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .on_click(cx.listener(|this, _, _, cx| this.create(cx)))
                            .child(if self.saving {
                                "Creating…"
                            } else {
                                "Create governed agent"
                            }),
                    )
                    .when_some(self.save_error.clone(), |el, error| {
                        el.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let editing = self.selected_agent();
        let body: AnyElement = if self.creating {
            self.render_create(cx)
        } else if let Some(agent) = editing.as_ref() {
            self.render_editor(agent, cx)
        } else {
            match (&self.agents, &self.error) {
                (Some(roster), _) => {
                    let cards = gallery_agents(roster);
                    let paper: gpui::Hsla = gpui::rgb(0xffffff).into();
                    let ink: gpui::Hsla = gpui::rgb(0x252525).into();
                    let plus_card = div()
                        .id("company-agent-new")
                        .w(px(GALLERY_CARD_WIDTH))
                        .h(px(GALLERY_CARD_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|style| style.bg(paper.opacity(0.92)))
                        .on_click(cx.listener(|this, _, _, cx| this.open_create(cx)))
                        .child(
                            div()
                                .text_size(px(25.0))
                                .font_weight(gpui::FontWeight::LIGHT)
                                .text_color(ink)
                                .child("+"),
                        );
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(18.0))
                        .when_some(self.save_notice.clone(), |el, notice| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.success)
                                    .child(notice),
                            )
                        })
                        .when_some(self.save_error.clone(), |el, error| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.danger)
                                    .child(error),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_x(px(28.0))
                                .gap_y(px(38.0))
                                .child(plus_card)
                                .children(cards.iter().map(|agent| Self::render_card(agent, cx))),
                        )
                        .into_any_element()
                }
                (None, Some(error)) => div()
                    .text_size(px(12.0))
                    .text_color(theme.danger)
                    .child(error.clone())
                    .into_any_element(),
                (None, None) => div()
                    .text_size(px(12.0))
                    .text_color(theme.text_faint)
                    .child("Loading the workforce roster…")
                    .into_any_element(),
            }
        };
        let gallery_mode = !self.creating && editing.is_none();
        let paper: gpui::Hsla = gpui::rgb(0xffffff).into();
        div()
            .id("company-os-agents")
            .size_full()
            .overflow_y_scroll()
            .when(gallery_mode, |el| el.bg(paper))
            .pt(px(Theme::TITLEBAR_HEIGHT + 18.0))
            .pb(px(40.0))
            .px(px(48.0))
            .child(div().max_w(px(1040.0)).mx_auto().child(body))
    }
}

#[derive(Clone)]
struct EvidenceDocument {
    path: Option<String>,
    encoding: String,
    content: Option<String>,
    content_base64: Option<String>,
    mime_type: Option<String>,
    byte_len: u64,
    digest: Option<String>,
}

/// A bounded evidence reader for the right pane. It loads the source only
/// after the operator clicks an activity row, then renders Markdown through
/// the same block parser used by the transcript.
pub struct CompanyEvidencePage {
    state: Entity<AppState>,
    activity: ActivityProjection,
    title: SharedString,
    document: Option<EvidenceDocument>,
    error: Option<SharedString>,
    loading: bool,
    load_task: Option<Task<()>>,
}

impl gpui::EventEmitter<CompanyEvidenceEvent> for CompanyEvidencePage {}

impl CompanyEvidencePage {
    pub fn new(
        state: Entity<AppState>,
        activity: ActivityProjection,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = evidence_title(&activity).into();
        let mut page = Self {
            state,
            activity,
            title,
            document: None,
            error: None,
            loading: false,
            load_task: None,
        };
        page.load(cx);
        page
    }

    pub fn tab_title(&self) -> SharedString {
        self.title.clone()
    }

    fn source_opener(&self, path: String, cx: &mut Context<Self>) -> Rc<dyn Fn(&mut gpui::App)> {
        let activity = workspace_file_activity(&path);
        let weak = cx.weak_entity();
        Rc::new(move |app| {
            let _ = weak.update(app, |_, cx| {
                cx.emit(CompanyEvidenceEvent::OpenEvidence(activity.clone()))
            });
        })
    }

    /// Evidence context is deliberately a short, two-line surface: identity
    /// and source on top, payload size below. The source chip is actionable so
    /// following a citation or key-file reference keeps the operator in the
    /// right pane instead of invoking Launch Services with a raw path.
    fn render_context_chips(
        &self,
        document: Option<&EvidenceDocument>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let location = self.activity.source_path.as_deref().map(source_location);
        let mut identity = div().flex().items_center().gap(px(6.0)).min_w_0();
        if self.activity.evidence_id.is_some() {
            identity = identity.child(evidence_chip(
                "company-evidence-chip-kind".into(),
                crate::icons::INFO_CIRCLE,
                "Evidence".into(),
                theme,
                None,
            ));
        }
        if let Some(location) = location {
            let label = match (location.line, location.column) {
                (Some(line), Some(column)) => format!("{}:{line}:{column}", location.path),
                (Some(line), None) => format!("{}:{line}", location.path),
                (None, _) => location.path.clone(),
            };
            identity = identity.child(evidence_chip(
                "company-evidence-chip-source".into(),
                crate::icons::DOCUMENT,
                label.into(),
                theme,
                Some(self.source_opener(location.path, cx)),
            ));
        }

        let mut root = div().flex().flex_col().gap(px(6.0)).child(identity);
        if let Some(document) = document {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(evidence_chip(
                        "company-evidence-chip-size".into(),
                        crate::icons::TAG,
                        format_bytes(document.byte_len).into(),
                        theme,
                        None,
                    ))
                    .when_some(document.mime_type.clone(), |el, mime| {
                        el.child(evidence_chip(
                            "company-evidence-chip-type".into(),
                            crate::icons::DOCUMENT,
                            mime.into(),
                            theme,
                            None,
                        ))
                    }),
            );
        }
        root.into_any_element()
    }

    fn link_handler(&self, cx: &mut Context<Self>) -> Rc<dyn Fn(String, &mut gpui::App)> {
        let weak = cx.weak_entity();
        let base_dir = self
            .activity
            .source_path
            .as_deref()
            .map(source_location)
            .map(|location| location.path)
            .and_then(|path| Path::new(&path).parent().map(Path::to_path_buf));
        Rc::new(move |url, app| {
            if let Some(path) = resolve_workspace_link(&url, base_dir.as_deref()) {
                let activity = workspace_file_activity(&path);
                if weak
                    .update(app, |_, cx| {
                        cx.emit(CompanyEvidenceEvent::OpenEvidence(activity))
                    })
                    .is_ok()
                {
                    return;
                }
            }
            if let Some(file_url) = native_file_url(&url, base_dir.as_deref()) {
                app.open_url(&file_url);
            } else if is_external_url(&url) {
                app.open_url(&url);
            }
        })
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS engine is not connected".into());
            return;
        };
        let local_root = self
            .state
            .read(cx)
            .selected_chat_row()
            .and_then(|chat| chat.cwd.clone())
            .or_else(|| {
                self.state
                    .read(cx)
                    .selected_space_row()
                    .map(|space| space.path.clone())
            })
            .map(|path| Path::new(&path).to_path_buf());
        let activity = self.activity.clone();
        self.loading = true;
        self.error = None;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = load_evidence_document(&engine, &activity, local_root.as_deref()).await;
            this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(document) => page.document = Some(document),
                    Err(error) => page.error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for CompanyEvidencePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let title = self.title.clone();
        let activity = self.activity.clone();
        let error = self.error.clone();
        let document = self.document.clone();
        let loading = self.loading;
        let body = document
            .as_ref()
            .map(|document| {
                let source = markdown_source(document, activity.source_path.as_deref());
                let tree = parse_full(&source);
                let options = RenderOptions::settled(
                    format!(
                        "company-evidence-{}",
                        activity
                            .evidence_id
                            .as_deref()
                            .unwrap_or(&activity.event_id)
                    )
                    .into(),
                );
                let mut options = options;
                options.link_handler = Some(self.link_handler(cx));
                render_tree(&tree, &options, &theme, window, &|_| None)
            })
            .unwrap_or_else(|| {
                div()
                    .text_size(px(12.0))
                    .text_color(theme.text_faint)
                    .child(if loading {
                        "Loading evidence…"
                    } else {
                        "Evidence is unavailable"
                    })
                    .into_any_element()
            });

        div()
            .id("company-evidence-reader")
            .size_full()
            .overflow_y_scroll()
            .px(px(24.0))
            .pt(px(18.0))
            .pb(px(32.0))
            .child(
                div()
                    .max_w(px(760.0))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                crate::icons::icon(crate::icons::DOCUMENT)
                                    .size(px(16.0))
                                    .text_color(theme.accent),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(16.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(evidence_meta(
                                &activity,
                                document.as_ref(),
                            ))),
                    )
                    .child(self.render_context_chips(document.as_ref(), &theme, cx))
                    .when_some(error, |el, error| {
                        el.child(
                            div()
                                .p(px(10.0))
                                .rounded(px(7.0))
                                .bg(theme.danger.opacity(0.10))
                                .text_size(px(12.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .child(body),
            )
    }
}

async fn load_evidence_document(
    engine: &crate::state::EngineHandle,
    activity: &ActivityProjection,
    local_root: Option<&Path>,
) -> Result<EvidenceDocument, String> {
    if let Some(path) = activity.source_path.as_deref() {
        let source = source_location(path);
        let workspace = engine
            .client()
            .call(
                methods::READ_WORKSPACE_FILE,
                serde_json::json!({ "path": source.path }),
            )
            .await;
        match workspace {
            Ok(value) => return decode_workspace_document(value),
            Err(path_error) => match read_local_workspace_document_after_error(
                &source.path,
                local_root,
                &path_error,
            ) {
                Ok(document) => return Ok(document),
                Err(error) if activity.evidence_id.is_none() => return Err(error),
                Err(_) => {}
            },
        }
    }
    let evidence_id = activity
        .evidence_id
        .as_deref()
        .ok_or_else(|| "This activity has no readable evidence source".to_owned())?;
    let value = engine
        .client()
        .call(
            methods::READ_COMPANY_EVIDENCE,
            serde_json::json!({
                "evidenceId": evidence_id,
                "digest": activity.digest,
            }),
        )
        .await
        .map_err(|error| format!("Evidence could not be read: {error}"))?;
    decode_evidence_document(value)
}

fn read_local_workspace_document_after_error(
    source_path: &str,
    local_root: Option<&Path>,
    path_error: &zeron_rpc::RpcError,
) -> Result<EvidenceDocument, String> {
    read_local_workspace_document(source_path, local_root).map_err(|local_error| {
        format!(
            "Evidence file could not be read: {path_error}; local fallback failed: {local_error}"
        )
    })
}

/// Last-resort reader when a brokered Company OS workspace read fails. Normal
/// evidence reads still cross the workspace broker above; this path is used
/// only for an existing local file under the selected workspace when the source
/// is relative.
fn read_local_workspace_document(
    source_path: &str,
    local_root: Option<&Path>,
) -> Result<EvidenceDocument, String> {
    const MAX_WORKSPACE_BYTES: u64 = 2 * 1024 * 1024;
    let path = Path::new(source_path);
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        local_root
            .ok_or_else(|| "relative evidence path has no local workspace root".to_owned())?
            .join(path)
    };
    let canonical = candidate
        .canonicalize()
        .map_err(|error| format!("local evidence path is unavailable: {error}"))?;
    if !path.is_absolute() {
        let root = local_root
            .ok_or_else(|| "relative evidence path has no local workspace root".to_owned())?
            .canonicalize()
            .map_err(|error| format!("local workspace root is unavailable: {error}"))?;
        if !canonical.starts_with(&root) {
            return Err("local evidence path escapes the selected workspace".into());
        }
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|error| format!("local evidence metadata is unavailable: {error}"))?;
    if !metadata.is_file() {
        return Err("local evidence source is not a file".into());
    }
    if metadata.len() > MAX_WORKSPACE_BYTES {
        return Err("local evidence exceeds the 2 MiB desktop limit".into());
    }
    let bytes = std::fs::read(&canonical)
        .map_err(|error| format!("local evidence file could not be read: {error}"))?;
    let (encoding, content, content_base64) = match String::from_utf8(bytes.clone()) {
        Ok(text) => ("utf-8".to_owned(), Some(text), None),
        Err(_) => ("base64".to_owned(), None, Some(BASE64.encode(bytes))),
    };
    let mime_type = canonical
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| match extension.to_ascii_lowercase().as_str() {
            "md" | "markdown" => "text/markdown",
            "json" => "application/json",
            "yaml" | "yml" => "text/yaml",
            "toml" => "text/plain",
            _ => "text/plain",
        })
        .map(str::to_owned);
    Ok(EvidenceDocument {
        path: Some(canonical.to_string_lossy().into_owned()),
        encoding,
        content,
        content_base64,
        mime_type,
        byte_len: metadata.len(),
        digest: None,
    })
}

fn decode_workspace_document(value: serde_json::Value) -> Result<EvidenceDocument, String> {
    let file: WorkspaceFileProjection = serde_json::from_value(value)
        .map_err(|error| format!("invalid workspace evidence response: {error}"))?;
    Ok(EvidenceDocument {
        path: Some(file.path),
        encoding: file.encoding,
        content: file.content,
        content_base64: file.content_base64,
        mime_type: file.mime_type,
        byte_len: file.byte_len,
        digest: None,
    })
}

fn decode_evidence_document(value: serde_json::Value) -> Result<EvidenceDocument, String> {
    let file: EvidenceFileProjection = serde_json::from_value(value)
        .map_err(|error| format!("invalid evidence response: {error}"))?;
    Ok(EvidenceDocument {
        path: file.path,
        encoding: file.encoding,
        content: file.content,
        content_base64: file.content_base64,
        mime_type: file.mime_type,
        byte_len: file.byte_len,
        digest: file.digest,
    })
}

fn evidence_title(activity: &ActivityProjection) -> String {
    let source = activity.source_path.as_deref().map(source_location);
    activity
        .source_path
        .as_deref()
        .and_then(|_| source.as_ref())
        .map(|source| source.path.as_str())
        .and_then(|path| path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| activity.evidence_id.clone())
        .unwrap_or_else(|| "Evidence".to_owned())
}

fn evidence_meta(activity: &ActivityProjection, document: Option<&EvidenceDocument>) -> String {
    let location = activity.source_path.as_deref().map(source_location);
    let source = location
        .as_ref()
        .map(|location| location.path.as_str())
        .or_else(|| document.and_then(|file| file.path.as_deref()))
        .unwrap_or("Company OS artifact");
    let mut parts = vec![source.to_owned()];
    if let Some(location) = location.as_ref() {
        match (location.line, location.column) {
            (Some(line), Some(column)) => parts.push(format!("line {line}, column {column}")),
            (Some(line), None) => parts.push(format!("line {line}")),
            (None, _) => {}
        }
    }
    if let Some(file) = document {
        parts.push(format!("{} bytes", file.byte_len));
        if let Some(digest) = file.digest.as_deref().or(activity.digest.as_deref()) {
            parts.push(digest.to_owned());
        }
    }
    parts.join(" · ")
}

/// A compact source/context chip used by the evidence reader. It borrows the
/// same low-contrast treatment as transcript tool chips, while keeping the
/// source path as the primary action instead of burying it in metadata text.
fn evidence_chip(
    id: SharedString,
    icon_path: &'static str,
    label: SharedString,
    theme: &Theme,
    action: Option<Rc<dyn Fn(&mut gpui::App)>>,
) -> AnyElement {
    let mut chip = div()
        .id(id)
        .max_w(px(320.0))
        .h(px(24.0))
        .min_w_0()
        .px(px(7.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(crate::theme::hairline(0.08))
        .bg(crate::theme::ink(0.035))
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(10.5))
        .text_color(theme.text_muted)
        .child(
            crate::icons::icon(icon_path)
                .size(px(12.0))
                .text_color(theme.text_muted),
        )
        .child(div().min_w_0().truncate().child(label));
    if let Some(action) = action {
        chip = chip
            .cursor_pointer()
            .hover(|style| style.bg(theme.glass_hover()).text_color(theme.text))
            .on_click(move |_, _, app| action(app));
    }
    chip.into_any_element()
}

fn markdown_source(document: &EvidenceDocument, activity_path: Option<&str>) -> String {
    let Some(content) = document.content.as_deref() else {
        let representation = if document.content_base64.is_some() {
            "base64 payload"
        } else {
            "no text payload"
        };
        return format!(
            "> Binary evidence is available but cannot be rendered as Markdown ({}; {}; {} bytes).",
            document.encoding, representation, document.byte_len
        );
    };
    let path = activity_path
        .or(document.path.as_deref())
        .unwrap_or_default();
    let path = source_location(path).path;
    let path_lower = path.to_ascii_lowercase();
    let mime = document.mime_type.as_deref().unwrap_or_default();
    let markdown = path_lower.ends_with(".md")
        || path_lower.ends_with(".markdown")
        || mime.contains("markdown");
    if markdown {
        content.to_owned()
    } else {
        let title = path
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or("evidence")
            .replace('"', "'");
        format!("```text title=\"{title}\"\n{content}\n```")
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        CompanyConnectorAccountProjection, CompanyConnectorProjection, EvidenceDocument, agent_hue,
        agent_initials, briefing_one_liner, connector_account_needs_attention, connector_formats,
        connector_matches_query, format_budget_dollars, format_bytes, is_external_url,
        markdown_source, native_file_url, parse_budget_dollars, read_local_workspace_document,
        read_local_workspace_document_after_error, resolve_workspace_link, source_location,
        user_facing_title,
    };

    #[test]
    fn every_roster_preset_has_an_embedded_portrait() {
        for (name, _, _) in super::ROSTER_PRESETS {
            assert!(
                super::preset_avatar(name).is_some(),
                "missing embedded avatar for preset {name}"
            );
        }
        assert!(
            super::preset_avatar("BUILDER").is_some(),
            "case-insensitive"
        );
        assert!(super::preset_avatar("someone_else").is_none());
    }

    #[test]
    fn gallery_labels_match_the_reference_roster() {
        assert_eq!(super::gallery_display_name("AGT_BUILDER"), "Agt. Builder");
        assert_eq!(super::gallery_display_name("berdy"), "Berdy");
        assert_eq!(super::gallery_display_name("pushback"), "Pushback");
    }

    #[test]
    fn machine_activity_titles_are_presented_as_readable_copy() {
        assert_eq!(
            user_facing_title("Company OS recorded beads_projection-reconciliation_event"),
            "Beads projection reconciliation event"
        );
        assert_eq!(
            user_facing_title("receipt: governed_workspace_write"),
            "Governed workspace write"
        );
    }

    #[test]
    fn budget_dollars_round_trip() {
        assert_eq!(format_budget_dollars(120_000), "1200");
        assert_eq!(format_budget_dollars(120_050), "1200.50");
        assert_eq!(format_budget_dollars(5), "0.05");
        assert_eq!(parse_budget_dollars(""), Ok(None));
        assert_eq!(parse_budget_dollars("  "), Ok(None));
        assert_eq!(parse_budget_dollars("1200"), Ok(Some(120_000)));
        assert_eq!(parse_budget_dollars("1200.5"), Ok(Some(120_050)));
        assert_eq!(parse_budget_dollars("1200.50"), Ok(Some(120_050)));
        assert_eq!(parse_budget_dollars("0.05"), Ok(Some(5)));
        for cents in [120_000_i64, 120_050, 5, 99, 100] {
            assert_eq!(
                parse_budget_dollars(&format_budget_dollars(cents)),
                Ok(Some(cents)),
                "round trip for {cents}"
            );
        }
        assert!(parse_budget_dollars("-5").is_err());
        assert!(parse_budget_dollars("12,00").is_err());
        assert!(parse_budget_dollars("1200.505").is_err());
        assert!(parse_budget_dollars("1e9").is_err());
        // Over the server's i32-cents range fails closed here, not on the wire.
        assert!(parse_budget_dollars("999999999999").is_err());
    }

    #[test]
    fn agent_initials_cover_roster_name_shapes() {
        assert_eq!(agent_initials("builder"), "B");
        assert_eq!(agent_initials("agt_builder"), "AB");
        assert_eq!(agent_initials("push-back"), "PB");
        assert_eq!(agent_initials("Ada Lovelace 2"), "AL");
        assert_eq!(agent_initials("---"), "?");
        assert_eq!(agent_initials(""), "?");
    }

    #[test]
    fn agent_hue_is_deterministic_and_normalized() {
        assert_eq!(agent_hue("builder"), agent_hue("builder"));
        assert_ne!(agent_hue("builder"), agent_hue("berdy"));
        for name in ["builder", "berdy", "choosey", "copycat", "?"] {
            let hue = agent_hue(name);
            assert!((0.0..1.0).contains(&hue), "hue {hue} for {name}");
        }
    }

    #[test]
    fn briefing_one_liner_takes_first_real_line_and_bounds_it() {
        assert_eq!(
            briefing_one_liner("# Persona\n\nHelps you work in Beri.\nMore detail."),
            Some("Persona".to_owned())
        );
        assert_eq!(
            briefing_one_liner("\n\n> - Practical partner for product work"),
            Some("Practical partner for product work".to_owned())
        );
        assert_eq!(briefing_one_liner("   \n\n"), None);
        let long = briefing_one_liner(&"x".repeat(400)).unwrap();
        assert_eq!(long.chars().count(), 121);
        assert!(long.ends_with('…'));
    }

    fn connector(runtime: &str) -> CompanyConnectorProjection {
        CompanyConnectorProjection {
            key: "github".into(),
            label: "GitHub".into(),
            category: "dev".into(),
            provider_key: "github".into(),
            auth_mode: "bearer".into(),
            native_runtime: runtime.into(),
            notes: "Code hosting, pull requests, and issues.".into(),
            trigger_kinds: vec!["webhook".into()],
            configured_connectors: 1,
            linked_accounts: 1,
            catalog_tools: 12,
        }
    }

    #[test]
    fn connector_registry_searches_identity_category_and_description() {
        let github = connector("native_or_mcp");
        for query in ["git", "github", "DEV", "pull request", "native"] {
            assert!(connector_matches_query(&github, query), "query {query}");
        }
        assert!(!connector_matches_query(&github, "calendar"));
    }

    #[test]
    fn connector_runtime_badges_are_truthful_and_bounded() {
        assert_eq!(
            connector_formats(&connector("native_or_mcp")),
            vec!["MCP", "NATIVE"]
        );
        assert_eq!(
            connector_formats(&connector("mcp_or_http")),
            vec!["MCP", "API"]
        );
        assert_eq!(connector_formats(&connector("provider_api")), vec!["API"]);
        assert_eq!(connector_formats(&connector("custom")), vec!["TOOL"]);
    }

    #[test]
    fn connector_attention_is_derived_from_redacted_health_facts() {
        let mut account = CompanyConnectorAccountProjection {
            account_id: "account-1".into(),
            provider: "github".into(),
            account_ref: "octo".into(),
            account_label: None,
            connector_key: Some("github".into()),
            status: "active".into(),
            scopes: vec!["repo".into()],
            has_auth_state: true,
            token_refresh_status: Some("healthy".into()),
            last_success_at: None,
            last_failure_at: None,
            last_error: None,
        };
        assert!(!connector_account_needs_attention(&account));
        account.token_refresh_status = Some("needs_reconsent".into());
        assert!(connector_account_needs_attention(&account));
    }

    #[test]
    fn memory_bytes_are_compact() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
    }

    #[test]
    fn markdown_evidence_stays_markdown_but_plain_files_get_a_code_well() {
        let markdown = EvidenceDocument {
            path: Some("notes/RESULT.MD".into()),
            encoding: "utf-8".into(),
            content: Some("# Result\n\n- verified".into()),
            content_base64: None,
            mime_type: None,
            byte_len: 18,
            digest: None,
        };
        assert_eq!(markdown_source(&markdown, None), "# Result\n\n- verified");
        assert_eq!(
            markdown_source(&markdown, Some("notes/RESULT.MD:12")),
            "# Result\n\n- verified"
        );

        let json = EvidenceDocument {
            path: Some("result.json".into()),
            encoding: "utf-8".into(),
            content: Some(r#"{"ok":true}"#.into()),
            content_base64: None,
            mime_type: Some("application/json".into()),
            byte_len: 11,
            digest: None,
        };
        assert_eq!(
            markdown_source(&json, None),
            "```text title=\"result.json\"\n{\"ok\":true}\n```"
        );
    }

    #[test]
    fn file_links_resolve_to_workspace_paths_without_launch_services() {
        assert_eq!(
            resolve_workspace_link("notes/result.md", Some(Path::new("docs"))),
            Some("docs/notes/result.md".into())
        );
        assert_eq!(
            resolve_workspace_link(
                "file:///workspace/docs/result%20final.md",
                Some(Path::new("/workspace"))
            ),
            Some("docs/result final.md".into())
        );
        assert_eq!(
            resolve_workspace_link("../outside.md", Some(Path::new("docs"))),
            None
        );
        assert_eq!(
            resolve_workspace_link("https://example.com/docs", Some(Path::new("docs"))),
            None
        );
    }

    #[test]
    fn existing_local_file_links_get_a_valid_file_uri_fallback() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a file.md"), "# file").unwrap();
        let uri = native_file_url("a file.md", Some(dir.path())).expect("file URI");
        assert!(uri.starts_with("file://"));
        assert!(uri.ends_with("/a%20file.md"));
    }

    #[test]
    fn only_external_uri_schemes_reach_the_platform_opener() {
        assert!(is_external_url("https://example.com/docs"));
        assert!(is_external_url("mailto:team@example.com"));
        assert!(!is_external_url("zeron-file:src/main.rs"));
        assert!(!is_external_url("file:///tmp/main.rs"));
        assert!(!is_external_url("/tmp/main.rs"));
        assert!(!is_external_url("missing.md"));
        assert!(!is_external_url(r"C:\\tmp\\main.rs"));
    }

    #[test]
    fn source_locations_send_only_the_path_to_the_file_broker() {
        assert_eq!(
            source_location(
                "external/company-os-desktop/crates/engine/src/company_surfaces.rs:551"
            ),
            super::SourceLocation {
                path: "external/company-os-desktop/crates/engine/src/company_surfaces.rs".into(),
                line: Some(551),
                column: None,
            }
        );
        assert_eq!(
            source_location("src/main.rs:42:7"),
            super::SourceLocation {
                path: "src/main.rs".into(),
                line: Some(42),
                column: Some(7),
            }
        );
    }

    #[test]
    fn closed_engine_can_render_a_local_workspace_file_without_opening_a_raw_path() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("docs")).unwrap();
        std::fs::write(
            directory.path().join("docs/result.md"),
            "# Result\n\nThe evidence is readable.",
        )
        .unwrap();
        let document =
            read_local_workspace_document("docs/result.md", Some(directory.path())).unwrap();
        assert_eq!(document.encoding, "utf-8");
        assert_eq!(
            document.content.as_deref(),
            Some("# Result\n\nThe evidence is readable.")
        );
        assert_eq!(
            markdown_source(&document, Some("docs/result.md:4")),
            "# Result\n\nThe evidence is readable."
        );
        assert!(read_local_workspace_document("../outside.md", Some(directory.path())).is_err());
    }

    #[test]
    fn broker_transport_failure_can_render_a_confined_local_workspace_file() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(directory.path().join("crates/engine/src")).unwrap();
        std::fs::write(
            directory
                .path()
                .join("crates/engine/src/company_surfaces.rs"),
            "// ZeroN key-file evidence\n",
        )
        .unwrap();
        let error = zeron_rpc::RpcError::Failed(
            "error sending request for url (http://127.0.0.1:3847/api/company/companies/test/workspace/file)"
                .into(),
        );

        let document = read_local_workspace_document_after_error(
            "crates/engine/src/company_surfaces.rs",
            Some(directory.path()),
            &error,
        )
        .unwrap();

        assert_eq!(
            document.content.as_deref(),
            Some("// ZeroN key-file evidence\n")
        );
        assert!(
            read_local_workspace_document_after_error(
                "../outside.rs",
                Some(directory.path()),
                &error
            )
            .is_err()
        );
    }
}
