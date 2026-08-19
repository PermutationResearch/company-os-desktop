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
    ActivityProjection, CompanyAgentProjection, CompanyAgentsProjection, CompanyHomeProjection,
    EvidenceFileProjection, FollowUpProjection, MemoryHealthProjection,
    WorkspaceEditReceiptProjection, WorkspaceFileProjection, compact_follow_up_title,
    project_activity,
};
use gpui::{
    AnyElement, Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*,
    px,
};
use zeron_rpc::methods;

use crate::composer::ComposerInput;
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
    _input_events: Vec<Subscription>,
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

impl Render for CompanyHomePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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

/// The read-only workforce gallery: one card per `company_agents` row. Purely
/// a projection — creating or adjusting an agent stays behind the governed
/// Company OS routes and lands in a later slice.
pub struct AgentsPage {
    state: Entity<AppState>,
    agents: Option<CompanyAgentsProjection>,
    error: Option<SharedString>,
    load_task: Option<Task<()>>,
}

impl AgentsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            state,
            agents: None,
            error: None,
            load_task: None,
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

    fn render_card(agent: &CompanyAgentProjection, theme: &Theme) -> AnyElement {
        let solid = gpui::hsla(agent_hue(&agent.name), 0.5, 0.55, 1.0);
        let is_authority = matches!(agent.role.to_ascii_lowercase().as_str(), "owner" | "admin");
        let inactive = agent.status != "active";
        let subtitle = agent.title.clone().unwrap_or_else(|| agent.role.clone());
        let persona = agent
            .briefing
            .as_deref()
            .and_then(briefing_one_liner)
            .unwrap_or_else(|| "No briefing yet".to_owned());
        div()
            .id(SharedString::from(format!(
                "company-agent-{}",
                agent.agent_id
            )))
            .w(px(208.0))
            .p(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.0))
            .when(inactive, |el| el.opacity(0.6))
            .child(
                div()
                    .size(px(56.0))
                    .rounded_full()
                    .bg(solid.opacity(0.2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(solid)
                            .child(SharedString::from(agent_initials(&agent.name))),
                    ),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.text)
                    .child(SharedString::from(agent.name.clone())),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted)
                    .child(SharedString::from(subtitle)),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(theme.text_faint)
                    .child(SharedString::from(persona)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(is_authority, |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(theme.accent.opacity(0.18))
                                .text_size(px(10.0))
                                .text_color(theme.accent)
                                .child(SharedString::from(agent.role.clone())),
                        )
                    })
                    .when(inactive, |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(theme.warning.opacity(0.18))
                                .text_size(px(10.0))
                                .text_color(theme.warning)
                                .child(SharedString::from(agent.status.clone())),
                        )
                    })
                    .when_some(agent.adapter_type.clone(), |el, adapter| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .bg(crate::theme::wash(0.06))
                                .text_size(px(10.0))
                                .text_color(theme.text_muted)
                                .child(SharedString::from(adapter)),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for AgentsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let refresh = cx.listener(|this, _, _, cx| this.load(cx));
        let body: AnyElement = match (&self.agents, &self.error) {
            (Some(roster), _) if roster.agents.is_empty() => div()
                .text_size(px(12.0))
                .text_color(theme.text_faint)
                .child("The Company OS roster is empty — agents created through Company OS will appear here.")
                .into_any_element(),
            (Some(roster), _) => div()
                .flex()
                .flex_wrap()
                .gap(px(14.0))
                .children(
                    roster
                        .agents
                        .iter()
                        .map(|agent| Self::render_card(agent, &theme)),
                )
                .into_any_element(),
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
        };
        let count = self
            .agents
            .as_ref()
            .map(|roster| roster.agents.len())
            .unwrap_or(0);
        div()
            .id("company-os-agents")
            .size_full()
            .overflow_y_scroll()
            .pt(px(Theme::TITLEBAR_HEIGHT + 18.0))
            .pb(px(40.0))
            .px(px(48.0))
            .child(
                div()
                    .max_w(px(980.0))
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
                                        .child(SharedString::from(if count > 0 {
                                            format!("Agents · {count}")
                                        } else {
                                            "Agents".to_owned()
                                        })),
                                ),
                            )
                            .child(
                                div()
                                    .id("company-agents-refresh")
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
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme.text_muted)
                            .child(
                                "Read-only projection of the governed Company OS workforce roster. \
                                 Adjusting an agent crosses the admission-checked Company OS routes.",
                            ),
                    )
                    .child(body),
            )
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
        EvidenceDocument, agent_hue, agent_initials, briefing_one_liner, format_bytes,
        is_external_url, markdown_source, native_file_url, read_local_workspace_document,
        read_local_workspace_document_after_error, resolve_workspace_link, source_location,
    };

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
