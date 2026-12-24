//! Native Company OS surfaces.
//!
//! These views are intentionally projections.  Goals, tasks, activity and
//! receipts come from the authenticated Company OS adapter; this module never
//! creates a local task database and never writes a workspace path directly.

use std::path::{Component, Path};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{Local, Utc};
use company_os_viewport::{
    ActivityProjection, CompanyAgentProjection, CompanyAgentsProjection,
    CompanyConnectorAccountProjection, CompanyConnectorProjection, CompanyConnectorsProjection,
    CompanyHomeProjection, CompanyPulseProjection, CompanySkillsProjection,
    CompanyWorkflowDashboardProjection, EvidenceFileProjection, FollowUpProjection,
    MemoryHealthProjection, PulseOpportunityProjection, WorkspaceEditReceiptProjection,
    WorkspaceFileProjection, compact_follow_up_title, project_activity,
};
use gpui::{
    AnyElement, Context, Entity, Image, ImageFormat, ObjectFit, Render, SharedString,
    StyledImage as _, Subscription, Task, Window, div, img, prelude::*, px,
};
use zeron_rpc::methods;

use crate::composer::{Composer, ComposerInput, ComposerInputEvent};
use crate::markdown::parse_full;
use crate::markdown::render::{RenderOptions, render_tree};
use crate::state::AppState;
use crate::theme::Theme;
use crate::workflow_story::readable_label;

/// Home navigation belongs to the shell, including existing conversations and
/// evidence tabs. Business records remain owned by Company OS.
#[derive(Debug, Clone)]
pub enum CompanyHomeEvent {
    WorkspaceUpdated,
    ReturnToChat,
    OpenEvidence(ActivityProjection),
    OpenAgents,
    OpenSkills,
    OpenWorkflows,
    OpenRun(String),
    /// A trace's governed VCS evidence points at this immutable Git commit.
    OpenGitCommit(zeron_proto::GitHistoryCommit),
    OpenConnectors,
    OpenConversation(String),
    OpenModelChat,
    /// Start a durable local 1:1 chat with one Company OS bot.
    ChatWithBot(BotChatSeed),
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
    let mut target = link_path(raw)?;
    if let Some((_, anchor)) = raw.split_once('#') {
        if target.to_ascii_lowercase().ends_with(".pdf") {
            let mut parts = anchor.split('&');
            if let Some(page) = parts.next()?.strip_prefix("page=").and_then(|s| s.parse::<usize>().ok()).filter(|n| *n>0) {
                target.push_str(&format!(":{page}"));
                if let Some(line) = parts.next().and_then(|s|s.strip_prefix("line=")).and_then(|s|s.parse::<usize>().ok()).filter(|n| *n>0) {
                    target.push_str(&format!(":{line}"));
                }
            }
        } else if let Some(line) = anchor.strip_prefix('L').and_then(|s|s.parse::<usize>().ok()).filter(|n| *n>0) {
            target.push_str(&format!(":{line}"));
        }
    }
    let path = Path::new(&target);
    if path.is_absolute() {
        // Compare against the root as given and as resolved: canonical
        // Windows paths carry a `\\?\` prefix that links never have.
        let base = base_dir?;
        let relative = base
            .canonicalize()
            .ok()
            .and_then(|base| path.strip_prefix(base).ok())
            .or_else(|| path.strip_prefix(base).ok())?;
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
    Some(file_url(&path))
}

#[cfg(not(windows))]
fn file_url(path: &Path) -> String {
    format!("file://{}", percent_encode_file_path(&path.to_string_lossy()))
}

/// `\\?\C:\dir` becomes `file:///C:/dir`, and `\\?\UNC\host\share` becomes
/// `file://host/share`.
#[cfg(windows)]
fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/");
    if let Some(share) = text.strip_prefix("UNC/").or_else(|| text.strip_prefix("//")) {
        return format!("file://{}", percent_encode_file_path(share));
    }
    match text.split_once(':') {
        Some((drive, rest)) => format!("file:///{drive}:{}", percent_encode_file_path(rest)),
        None => format!("file:///{}", percent_encode_file_path(&text)),
    }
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
        let path = percent_decode(&path)?;
        // `file:///C:/dir` names the drive path `C:/dir`.
        match path.strip_prefix('/') {
            Some(drive) if cfg!(windows) && drive.as_bytes().get(1) == Some(&b':') => {
                drive.to_owned()
            }
            _ => path,
        }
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

fn percent_encode_file_path(path: &str) -> String {
    path.bytes()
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

/// Company projections, the governed workspace editor, and the shell's shared
/// work composer. Home owns no separate conversation or business ledger.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceListing {
    schema: String,
    company_id: String,
    path: String,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    entries: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceEntry {
    name: String,
    path: String,
    kind: String,
    #[serde(default)]
    size_bytes: Option<u64>,
    #[serde(default)]
    modified_at: Option<String>,
}

impl WorkspaceEntry {
    fn is_dir(&self) -> bool {
        self.kind == "dir"
    }
}

fn workspace_parent(path: &str) -> Option<String> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        return None;
    }
    Some(
        path.rsplit_once('/')
            .map(|(parent, _)| parent)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn workspace_breadcrumbs(path: &str) -> Vec<(String, String)> {
    let mut out = vec![("Workspace".to_owned(), String::new())];
    let mut current = String::new();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(component);
        out.push((component.to_owned(), current.clone()));
    }
    out
}

fn filter_workspace_entries(entries: &[WorkspaceEntry], query: &str) -> Vec<WorkspaceEntry> {
    let query = query.trim().to_lowercase();
    let mut filtered: Vec<_> = entries
        .iter()
        .filter(|entry| {
            query.is_empty()
                || entry.name.to_lowercase().contains(&query)
                || entry.path.to_lowercase().contains(&query)
        })
        .cloned()
        .collect();
    filtered.sort_by(|left, right| {
        right
            .is_dir()
            .cmp(&left.is_dir())
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    filtered
}

fn workspace_image(file: &WorkspaceFileProjection) -> Option<Arc<Image>> {
    let encoded = file.content_base64.as_deref()?;
    let bytes = BASE64.decode(encoded).ok()?;
    let format = match file.mime_type.as_deref().unwrap_or_default() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/svg+xml" => ImageFormat::Svg,
        "image/bmp" => ImageFormat::Bmp,
        "image/tiff" => ImageFormat::Tiff,
        _ => crate::attachments::format_by_extension(Path::new(&file.path))?,
    };
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

pub struct CompanyHomePage {
    desk: desk::Desk,
    state: Entity<AppState>,
    composer: Entity<Composer>,
    home: Option<CompanyHomeProjection>,
    attached: bool,
    control: control::ControlState,
    latest_run_by_task: std::collections::HashMap<String, String>,
    roster: Option<CompanyAgentsProjection>,
    company_name: Option<SharedString>,
    first_run: Option<first_run::FirstRunEvidence>,
    loading: bool,
    work_goal: Option<String>,
    work_attention_only: bool,
    task_detail: Option<Entity<tasks::TaskDetailPage>>,
    task_detail_event: Option<Subscription>,
    pulse: Option<CompanyPulseProjection>,
    memory: Option<MemoryHealthProjection>,
    operational_health: Option<serde_json::Value>,
    error: Option<SharedString>,
    status: Option<SharedString>,
    path_input: Entity<ComposerInput>,
    content_input: Entity<ComposerInput>,
    file: Option<WorkspaceFileProjection>,
    workspace_listing: Option<WorkspaceListing>,
    workspace_image: Option<Arc<Image>>,
    workspace_preview: bool,
    workspace_loading: bool,
    receipt: Option<WorkspaceEditReceiptProjection>,
    load_task: Option<Task<()>>,
    model_check_task: Option<Task<()>>,
    file_task: Option<Task<()>>,
    write_task: Option<Task<()>>,
    refresh_task: Option<Task<()>>,
    workspace_open: bool,
    memory_details_open: bool,
    work_details_open: bool,
    overview_open: bool,
    beads_open: bool,
    traces_open: bool,
    /// Which Bots page is showing; `None` when Home shows its regular tabs.
    bots_section: Option<agent_groups::BotsSection>,
    beads_panel: Option<Entity<beads::BeadsPanel>>,
    traces_panel: Option<Entity<traces::TraceExplorerPage>>,
    workspace_visible: bool,
    agent_chat_panel: Entity<agent_chat::CompanyAgentChatPage>,
    bots_panel: Option<Entity<agent_groups::CompanyAgentGroupsPage>>,
    bots_events: Option<Subscription>,
    trace_events: Option<Subscription>,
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
        "active" | "in_progress" | "running" => "In progress",
        "open" | "pending" | "queued" => "Queued",
        "cancelled" | "canceled" => "Cancelled",
        "paused" => "Paused",
        "done" | "completed" | "complete" | "closed" => "Complete",
        "blocked" => "Blocked",
        "requires_human" | "awaiting_approval" => "Needs your review",
        "waiting_admin" => "Waiting for administrator",
        "close_pending" => "Completion pending review",
        "failed" | "error" => "Failed",
        _ => "Status unavailable",
    }
}

impl CompanyHomePage {
    /// Route every roster-bot entry point through its Company OS room/task
    /// executor. The person initiates work; the bot retains its own authority.
    pub(crate) fn open_bot_chat(&mut self, seed: BotChatSeed, cx: &mut Context<Self>) {
        self.select_bots_section(agent_groups::BotsSection::Bots, cx);
        if let Some(panel) = &self.bots_panel {
            panel.update(cx, |panel, cx| {
                panel.open_agent(seed.agent_id, seed.name, cx)
            });
        }
    }

    pub(crate) fn company_name(&self) -> Option<SharedString> {
        self.company_name.clone()
    }

    pub(crate) fn authorized_id(&self) -> Option<&str> {
        self.first_run
            .as_ref()
            .filter(|f| f.has_authorized_company())?
            .company_id
            .as_deref()
    }

    pub(crate) fn workspace_focus(&self) -> Option<SharedString> {
        let id = self.authorized_id()?;
        let home = self.home.as_ref().filter(|home| home.company_id == id)?;
        home.goals
            .iter()
            .filter(|g| {
                g.company_id == id
                    && starters::business_title(&g.title)
                    && matches!(
                        g.status.as_str(),
                        "active" | "open" | "planned" | "in_progress"
                    )
            })
            .min_by_key(|g| self.work_goal.as_deref() != Some(&g.goal_id))
            .map(|g| g.title.clone().into())
    }

    pub(crate) fn awaiting_review(&self) -> usize {
        let Some(id) = self.authorized_id() else {
            return 0;
        };
        self.home
            .iter()
            .filter(|home| home.company_id == id)
            .flat_map(|home| &home.tasks)
            .filter(|t| {
                t.company_id == id
                    && queue::unfinished(t)
                    && starters::business_title(&t.title)
                    && (matches!(
                        t.state.as_str(),
                        "waiting_admin" | "requires_human" | "awaiting_approval" | "close_pending"
                    ) || t.attention == company_os_viewport::AttentionKind::ApprovalRequired)
            })
            .count()
    }

    pub(crate) fn workflow_tasks(&self) -> Vec<(String, String)> {
        let Some(id) = self.authorized_id() else {
            return Vec::new();
        };
        let Some(home) = self.home.as_ref().filter(|h| h.company_id == id) else {
            return Vec::new();
        };
        self.desk
            .saved
            .ordered(home)
            .into_iter()
            .map(|t| (t.task_id, t.title))
            .collect()
    }

    fn refresh_starters(&self, cx: &mut Context<Self>) {
        let mut next = starters::Starters::for_workspace(
            self.first_run.as_ref(),
            self.home.as_ref(),
            self.pulse.as_ref(),
            self.work_goal.as_deref(),
        );
        self.personalize(&mut next);
        let home = cx.weak_entity();
        self.agent_chat_panel.update(cx, |chat, cx| {
            chat.set_workspace(home, self.authorized_id(), self.roster.as_ref(), next, cx);
        });
    }

    pub(crate) fn show_chat_home(&mut self, cx: &mut Context<Self>) {
        self.desk.inbox = false;
        self.desk.draft = None;
        self.refresh_starters(cx);
        self.leave_bots(cx);
        self.workspace_visible = false;
        self.task_detail = None;
        self.work_details_open = false;
        cx.notify();
    }

    fn select_home_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        self.desk.inbox = false;
        self.desk.draft = None;
        self.workspace_visible = true;
        self.overview_open = id == "home-overview-tab";
        self.beads_open = id == "home-beads-tab";
        self.traces_open = id == "home-traces-tab";
        match id {
            "home-bots-tab" => self.select_bots_section(agent_groups::BotsSection::Bots, cx),
            "home-agent-chat-tab" => {
                self.select_bots_section(agent_groups::BotsSection::AgentChat, cx)
            }
            _ => self.leave_bots(cx),
        }
        if self.beads_open {
            if let Some(panel) = &self.beads_panel {
                panel.update(cx, |panel, cx| panel.refresh(cx));
            } else {
                let state = self.state.clone();
                self.beads_panel = Some(cx.new(|cx| beads::BeadsPanel::new(state, cx)));
            }
        }
        if self.traces_open {
            if let Some(panel) = &self.traces_panel {
                panel.update(cx, |panel, cx| panel.refresh(cx));
            } else {
                let state = self.state.clone();
                let panel = cx.new(|cx| traces::TraceExplorerPage::new(state, cx));
                self.trace_events = Some(cx.subscribe(
                    &panel,
                    |_, _, event: &traces::TraceExplorerEvent, cx| match event {
                        traces::TraceExplorerEvent::OpenGitCommit(commit) => {
                            cx.emit(CompanyHomeEvent::OpenGitCommit(commit.clone()));
                        }
                    },
                ));
                self.traces_panel = Some(panel);
            }
        }
        cx.notify();
    }

    /// Switch the page behind the Bots bottom bar without leaving Bots.
    fn select_bots_section(&mut self, section: agent_groups::BotsSection, cx: &mut Context<Self>) {
        self.desk.inbox = false;
        self.desk.draft = None;
        use agent_groups::BotsSection;
        self.refresh_starters(cx);
        self.workspace_visible = true;
        let previous = self.bots_section.replace(section);
        self.overview_open = false;
        self.beads_open = false;
        self.traces_open = false;
        self.work_details_open = false;
        if previous != Some(section) {
            self.task_detail = None;
        }
        let roster_section = matches!(section, BotsSection::Bots | BotsSection::Sessions);
        if roster_section {
            let sessions = section == BotsSection::Sessions;
            let was_roster = matches!(previous, Some(BotsSection::Bots | BotsSection::Sessions));
            if let Some(panel) = &self.bots_panel {
                panel.update(cx, |panel, cx| {
                    panel.set_sessions_open(sessions, cx);
                    if !was_roster {
                        panel.refresh(cx);
                        panel.resume(cx);
                    }
                });
            } else {
                let state = self.state.clone();
                let cached_roster = self.roster.clone();
                let panel = cx
                    .new(|cx| agent_groups::CompanyAgentGroupsPage::new(state, cached_roster, cx));
                self.bots_events = Some(cx.subscribe(
                    &panel,
                    |this, _, event: &agent_groups::CompanyAgentGroupsEvent, cx| match event {
                        agent_groups::CompanyAgentGroupsEvent::Close => {
                            this.select_home_tab("home-recent-tab", cx);
                        }
                        agent_groups::CompanyAgentGroupsEvent::ChatWithBot(seed) => {
                            cx.emit(CompanyHomeEvent::ChatWithBot(seed.clone()));
                        }
                        agent_groups::CompanyAgentGroupsEvent::OpenConversation(chat_id) => {
                            cx.emit(CompanyHomeEvent::OpenConversation(chat_id.clone()));
                        }
                    },
                ));
                panel.update(cx, |panel, cx| {
                    panel.set_sessions_open(sessions, cx);
                    panel.refresh(cx);
                });
                self.bots_panel = Some(panel);
            }
        } else if let Some(panel) = &self.bots_panel {
            // An open room polls every few seconds; stop while it is hidden.
            panel.update(cx, |panel, _| panel.pause());
        }
        cx.notify();
    }

    fn leave_bots(&mut self, cx: &mut Context<Self>) {
        if self.bots_section.take().is_some() {
            self.task_detail = None;
        }
        if let Some(panel) = &self.bots_panel {
            panel.update(cx, |panel, _| panel.pause());
        }
    }

    fn select_task(&mut self, task_id: String, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let in_bots = self.bots_section.is_some();
        let from_list = self.work_details_open || in_bots;
        let detail = cx.new(|cx| {
            tasks::TaskDetailPage::new(state, task_id, cx).with_back_label(if self.desk.inbox {
                "Back to Inbox"
            } else if from_list {
                "Back to tasks"
            } else {
                "Back to Home"
            })
        });
        self.task_detail_event = Some(cx.subscribe(
            &detail,
            move |this, _, event, cx| match event {
                tasks::TaskDetailEvent::Back => {
                    this.task_detail = None;
                    // Inside Bots the Tasks page is the list; outside it the
                    // list is the Home work-details view.
                    this.work_details_open = from_list && !in_bots;
                    cx.notify();
                }
                tasks::TaskDetailEvent::OpenRun(run_id) => {
                    cx.emit(CompanyHomeEvent::OpenRun(run_id.clone()));
                }
            },
        ));
        self.task_detail = Some(detail);
        cx.notify();
    }

    pub fn new(
        state: Entity<AppState>,
        composer: Entity<Composer>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input_events = vec![
            cx.observe(&state, |page: &mut Self, state, cx| {
                let attached = state.read(cx).engine().is_some();
                if attached != page.attached {
                    page.attached = attached;
                    page.load(cx);
                }
                cx.notify();
            }),
            cx.observe(&composer, |_, _, cx| cx.notify()),
        ];
        let path_input = cx.new(|cx| ComposerInput::new("File path inside your workspace", cx));
        let content_input = cx.new(|cx| ComposerInput::new("File contents", cx));
        let mut input_events = input_events;
        input_events.push(cx.observe(&path_input, |_, _, cx| cx.notify()));
        input_events.push(cx.observe(&content_input, |_, _, cx| cx.notify()));
        let agent_chat_panel =
            cx.new(|cx| agent_chat::CompanyAgentChatPage::new(composer.clone(), cx));
        let mut page = Self {
            desk: desk::Desk::default(),
            attached: state.read(cx).engine().is_some(),
            state,
            composer,
            home: None,
            control: control::ControlState::default(),
            latest_run_by_task: std::collections::HashMap::new(),
            roster: None,
            company_name: None,
            first_run: None,
            loading: false,
            work_goal: None,
            work_attention_only: false,
            task_detail: None,
            task_detail_event: None,
            pulse: None,
            memory: None,
            operational_health: None,
            error: None,
            status: None,
            path_input,
            content_input,
            file: None,
            workspace_listing: None,
            workspace_image: None,
            workspace_preview: false,
            workspace_loading: false,
            receipt: None,
            load_task: None,
            model_check_task: None,
            file_task: None,
            write_task: None,
            refresh_task: None,
            workspace_open: false,
            memory_details_open: false,
            work_details_open: false,
            overview_open: false,
            beads_open: false,
            traces_open: false,
            bots_section: None,
            beads_panel: None,
            traces_panel: None,
            workspace_visible: false,
            agent_chat_panel,
            bots_panel: None,
            bots_events: None,
            trace_events: None,
            _input_events: input_events,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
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
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.load_task = None;
            self.loading = false;
            self.clear_company();
            self.first_run = None;
            self.error = None;
            self.refresh_starters(cx);
            cx.emit(CompanyHomeEvent::WorkspaceUpdated);
            cx.notify();
            return;
        };
        if self.loading {
            return;
        }
        self.loading = true;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            // The verified company and its work are sufficient for chat. Don't
            // hold the first frame behind memory, health or roster diagnostics.
            let mut delays = [250, 500, 1000, 2000, 4000, 8000].into_iter();
            let first = loop {
                let result = client
                    .call(
                        methods::READ_COMPANY_FIRST_RUN,
                        serde_json::json!({"deferModelCheck":true}),
                    )
                    .await;
                let first = result
                    .ok()
                    .and_then(|v| serde_json::from_value::<first_run::FirstRunEvidence>(v).ok())
                    .unwrap_or_else(|| first_run::FirstRunEvidence {
                        issue_code: Some("api_unavailable".into()),
                        ..Default::default()
                    });
                if first.has_authorized_company()
                    || !matches!(
                        first.issue_code.as_deref(),
                        Some("api_unavailable" | "database_unavailable")
                    )
                {
                    break first;
                }
                let Some(delay) = delays.next() else {
                    break first;
                };
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
            };
            let check_models = first.issue_code.as_deref() == Some("model_checking");
            let authorized = first.has_authorized_company();
            let id = first.company_id.clone();
            let Ok(()) = this.update(cx, |page, cx| {
                if !authorized || page.authorized_id() != id.as_deref() {
                    page.clear_company();
                    if authorized && let Some(id) = &id {
                        page.desk.saved = crate::settings::current(cx)
                            .company_desks
                            .remove(id)
                            .unwrap_or_default();
                        page.work_goal = page.desk.saved.goal.clone();
                    }
                }
                page.company_name = first
                    .company_name
                    .clone()
                    .filter(|_| authorized)
                    .map(Into::into);
                // Keep the company visible while the broker checks quota. A slow
                // probe must survive the next ten-second records refresh.
                if check_models && page.model_check_task.is_none() {
                    let engine = engine.clone();
                    let expected = first.company_id.clone();
                    page.model_check_task = Some(cx.spawn(async move |this, cx| {
                        let verified = engine
                            .client()
                            .call(methods::READ_COMPANY_FIRST_RUN, serde_json::json!({}))
                            .await
                            .ok()
                            .and_then(|v| {
                                serde_json::from_value::<first_run::FirstRunEvidence>(v).ok()
                            });
                        this.update(cx, |page, cx| {
                            page.model_check_task = None;
                            if let Some(verified) = verified
                                && verified.company_id == expected
                                && verified.has_authorized_company()
                                && page.authorized_id() == expected.as_deref()
                            {
                                page.first_run = Some(verified);
                                cx.notify();
                            }
                        })
                        .ok();
                    }));
                }
                page.first_run = Some(first);
                page.loading = authorized;
                page.refresh_starters(cx);
                cx.emit(CompanyHomeEvent::WorkspaceUpdated);
                cx.notify();
            }) else {
                return;
            };
            if !authorized {
                return;
            }
            let Some(id) = id else { return };
            let records = client
                .call(methods::READ_COMPANY_HOME, serde_json::json!({}))
                .await;
            let records = records
                .ok()
                .and_then(|v| serde_json::from_value::<CompanyHomeProjection>(v).ok());
            if this
                .update(cx, |page, cx| {
                    if let Some(records) = records.filter(|h| h.company_id == id) {
                        page.desk.saved.refresh(&records);
                        page.home = Some(records);
                        if page.desk.inbox {
                            page.read_decisions(cx);
                        }
                        page.error = None;
                    } else {
                        page.error = Some(
                            if page.home.is_some() {
                                "Showing the last task list. Retrying automatically."
                            } else {
                                "Tasks are taking longer to load. Retrying automatically."
                            }
                            .into(),
                        );
                    }
                    page.refresh_starters(cx);
                    cx.emit(CompanyHomeEvent::WorkspaceUpdated);
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let (memory, pulse, roster, workflows, health) = futures::join!(
                client.call(methods::READ_MEMORY_HEALTH, serde_json::json!({})),
                client.call(methods::READ_COMPANY_PULSE, serde_json::json!({})),
                client.call(methods::READ_COMPANY_AGENTS, serde_json::json!({})),
                client.call(methods::READ_COMPANY_WORKFLOWS, serde_json::json!({})),
                client.call(methods::READ_OPERATIONAL_HEALTH, serde_json::json!({})),
            );
            this.update(cx, |page, cx| {
                page.loading = false;
                if page.authorized_id() != Some(id.as_str()) {
                    return;
                }
                if let Some(dashboard) = workflows
                    .ok()
                    .and_then(|v| {
                        serde_json::from_value::<CompanyWorkflowDashboardProjection>(v).ok()
                    })
                    .filter(|d| d.company_id == id && !d.stale)
                {
                    page.latest_run_by_task.clear();
                    for run in dashboard.runs {
                        if let Some(task) = run.task_id.filter(|s| !s.trim().is_empty()) {
                            page.latest_run_by_task.entry(task).or_insert(run.run_id);
                        }
                    }
                }
                page.roster = roster
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .filter(|r: &CompanyAgentsProjection| r.company_id == id);
                page.memory = memory.ok().and_then(|v| serde_json::from_value(v).ok());
                page.pulse = pulse
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .filter(|p: &CompanyPulseProjection| p.company_id == id);
                page.operational_health = health.ok().filter(|v| {
                    v["schema"] == "hsm.company_os.operational_health.v1" && v["company_id"] == id
                });
                page.refresh_starters(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn clear_company(&mut self) {
        self.model_check_task = None;
        self.desk = desk::Desk::default();
        self.company_name = None;
        self.home = None;
        self.pulse = None;
        self.roster = None;
        self.memory = None;
        self.operational_health = None;
        self.work_goal = None;
        self.task_detail = None;
        self.task_detail_event = None;
        self.latest_run_by_task.clear();
        self.bots_panel = None;
        self.bots_section = None;
        self.beads_panel = None;
        self.traces_panel = None;
        self.error = None;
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
                    methods::READ_COMPANY_WORKSPACE_FILE,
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
                        page.workspace_image = workspace_image(&file);
                        let editable = file.content.is_some();
                        let content = file.content.clone().unwrap_or_else(|| {
                            if page.workspace_image.is_some() {
                                "[Image preview — binary editing is disabled]".to_owned()
                            } else {
                                "[Binary workspace file — text editing is disabled]".to_owned()
                            }
                        });
                        page.path_input
                            .update(cx, |input, cx| input.set_text(file.path.clone(), cx));
                        page.content_input
                            .update(cx, |input, cx| input.set_text(content, cx));
                        page.file = Some(file);
                        page.workspace_preview = page.workspace_image.is_some()
                            || page.file.as_ref().is_some_and(|file| {
                                file.path.to_ascii_lowercase().ends_with(".md")
                            });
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

    fn toggle_workspace(&mut self, cx: &mut Context<Self>) {
        self.workspace_open = !self.workspace_open;
        if self.workspace_open && self.workspace_listing.is_none() {
            self.list_workspace(String::new(), cx);
        }
        cx.notify();
    }

    fn list_workspace(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        if self.workspace_loading {
            return;
        }
        self.workspace_loading = true;
        self.status = Some("Loading workspace tree…".into());
        self.file_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::LIST_WORKSPACE_FILES,
                    serde_json::json!({ "path": path }),
                )
                .await
                .and_then(|value| {
                    serde_json::from_value::<WorkspaceListing>(value)
                        .map_err(|error| zeron_rpc::RpcError::Failed(error.to_string()))
                });
            this.update(cx, |page, cx| {
                page.workspace_loading = false;
                match result {
                    Ok(listing) => {
                        page.workspace_listing = Some(listing);
                        page.path_input
                            .update(cx, |input, cx| input.set_text("", cx));
                        page.status = None;
                    }
                    Err(error) => {
                        page.status = Some(format!("Workspace listing failed: {error}").into())
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn open_workspace_entry(&mut self, entry: WorkspaceEntry, cx: &mut Context<Self>) {
        if entry.is_dir() {
            self.list_workspace(entry.path, cx);
            return;
        }
        self.path_input
            .update(cx, |input, cx| input.set_text(entry.path, cx));
        self.read_file(cx);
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
                    methods::WRITE_COMPANY_WORKSPACE_FILE,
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

    fn decide_pulse(
        &mut self,
        opportunity: PulseOpportunityProjection,
        decision: &'static str,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.status = Some(if decision == "accept" {
            "Creating a governed task from Pulse…".into()
        } else {
            "Recording the Pulse decision…".into()
        });
        self.write_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::DECIDE_COMPANY_PULSE,
                    serde_json::json!({
                        "opportunityId": opportunity.id,
                        "decision": decision,
                    }),
                )
                .await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => {
                        let receipt = value
                            .get("receiptId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("recorded");
                        page.status = Some(if decision == "accept" {
                            format!("Pulse task created · receipt {receipt}").into()
                        } else {
                            format!("Pulse dismissed · receipt {receipt}").into()
                        });
                        page.load(cx);
                    }
                    Err(error) => {
                        page.status = Some(format!("Pulse decision failed: {error}").into())
                    }
                }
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

    fn open_activity_record(&mut self, activity: ActivityProjection, cx: &mut Context<Self>) {
        if activity.evidence_id.is_some() || activity.source_path.is_some() {
            self.open_evidence(activity, cx);
        } else if activity.origin.as_deref() == Some("system") {
            if let Some(subject_id) = activity.subject_id {
                match activity.subject_type.as_deref() {
                    Some("task") => self.select_task(subject_id, cx),
                    Some("agent_run") => cx.emit(CompanyHomeEvent::OpenRun(subject_id)),
                    _ => {}
                }
            }
        }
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
                let openable = row.evidence_id.is_some()
                    || row.source_path.is_some()
                    || (row.origin.as_deref() == Some("system")
                        && row.subject_id.is_some()
                        && matches!(row.subject_type.as_deref(), Some("task" | "agent_run")));
                let activity = row.clone();
                let key_activity = activity.clone();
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
                                    .child(SharedString::from(user_facing_title(&row.summary))),
                            )
                            .when_some(ux_context::contribution_context(row), |el, contribution| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted)
                                        .child(SharedString::from(contribution)),
                                )
                            })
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
                        .role(gpui::Role::Button)
                        .aria_label(SharedString::from(format!(
                            "Review record: {}",
                            user_facing_title(&row.summary)
                        )))
                        .tab_index(0)
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.glass_hover()))
                        .focus_visible(|style| style.bg(theme.element_active))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_activity_record(activity.clone(), cx)
                        }))
                        .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                                cx.stop_propagation();
                                this.open_activity_record(key_activity.clone(), cx);
                            }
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

#[allow(dead_code)]
mod agent_adapt;
mod agent_builder;
mod agent_capabilities;
mod agent_chat;
mod checkins;
pub(crate) use checkins::CheckIn;
mod desk;
#[cfg(target_os = "macos")]
mod pdf_text;
pub(crate) use desk::DeskPreferences;
mod control;
mod starters;
pub(crate) mod task_workspace;
#[cfg(test)]
pub(crate) use agent_chat::example_home;
mod agent_groups;
mod world;
pub(crate) use agent_groups::BotChatSeed;
mod agent_settings;
mod agent_work;
mod beads;
mod first_run;
mod lessons;
mod overview;
#[cfg(test)]
mod presentation_tests;
mod profile;
mod queue;
mod recovery;
mod reporting;
mod traces;
mod ux_context;
pub(crate) use agent_work::AgentWorkEvent;
pub(crate) mod tasks;
pub use lessons::LessonsPage;

impl Render for CompanyHomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_friendly(window, cx)
    }
}

fn assigned_skills_outside_catalog(
    agent: &CompanyAgentProjection,
    catalog: Option<&CompanySkillsProjection>,
) -> Vec<String> {
    agent
        .skill_refs
        .iter()
        .filter(|skill_ref| {
            !catalog.is_some_and(|catalog| {
                catalog
                    .skills
                    .iter()
                    .any(|skill| skill.slug.eq_ignore_ascii_case(skill_ref))
            })
        })
        .cloned()
        .collect()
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

    pub(crate) fn revisit(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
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
            let client = engine.client();
            let (skills, agents) = futures::join!(
                client.call(methods::READ_COMPANY_SKILLS, serde_json::json!({})),
                client.call(methods::READ_COMPANY_AGENTS, serde_json::json!({})),
            );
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
                    (Err(_), _) | (_, Err(_)) => {
                        page.skills = None;
                        page.agents = None;
                        page.error = Some("Couldn’t load skills. Refresh to try again.".into());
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let pane_height = (f32::from(window.viewport_size().height) - 230.0).max(300.0);
        let paper = theme.surface;
        let surface = theme.bg;
        let surface_alt = theme.surface_card;
        let ink = theme.text;
        let secondary = theme.text_muted;
        let tertiary = theme.text_faint;
        let border = theme.border;
        let green = theme.text;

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
        let mut skill_rows: Vec<AnyElement> = self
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
                                    .text_size(px(12.0))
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
                                                    .text_size(px(12.0))
                                                    .text_color(secondary)
                                                    .child(SharedString::from(skill.slug.clone())),
                                            ),
                                    )
                                    .child(div().text_size(px(12.0)).text_color(secondary).child(
                                        SharedString::from(if skill.description.is_empty() {
                                            skill.skill_path.clone()
                                        } else {
                                            skill.description.clone()
                                        }),
                                    ))
                                    .child(div().text_size(px(12.0)).text_color(tertiary).child(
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

        if let Some(agent) = &selected {
            let missing = assigned_skills_outside_catalog(agent, self.skills.as_ref());
            if !missing.is_empty() {
                skill_rows.insert(0, div().p(px(16.0)).bg(surface_alt).flex().flex_col().gap(px(10.0))
                    .child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::MEDIUM).text_color(ink).child("Other saved assignments"))
                    .child(div().text_size(px(12.0)).line_height(px(18.0)).text_color(secondary)
                        .child("These assignments are saved on this agent. Their details are not included in the current company catalog."))
                    .children(missing.into_iter().map(|skill_ref| div().text_size(px(13.0)).text_color(ink)
                        .child(SharedString::from(format!("✓ {skill_ref}"))))).into_any_element());
            }
        }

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
            .px(px(24.0))
            .child(
                div()
                    .max_w(px(1080.0))
                    .mx_auto()
                    .min_h_0()
                    .p(px(20.0))
                    .rounded(px(12.0))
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
                                            .text_size(px(28.0))
                                            .font_weight(gpui::FontWeight::LIGHT)
                                            .text_color(ink)
                                            .child("Skills"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(secondary)
                                            .child("Manage the company catalog and each agent's governed assignments."),
                                    ),
                            )
                            .child(
                                div()
                                    .id("company-skills-refresh")
                                    .cursor_pointer()
                                    .on_click(refresh)
                                    .text_size(px(12.0))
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
                                .bg(theme.danger.opacity(0.08))
                                .text_size(px(12.0))
                                .text_color(theme.danger)
                                .child(error),
                        )
                    })
                    .when_some(self.notice.clone(), |el, notice| {
                        el.child(
                            div()
                                .mb(px(12.0))
                                .text_size(px(12.0))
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
                                    .w(px(220.0))
                                    .flex_none()
                                    .h(px(pane_height))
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
                                                    .text_size(px(12.0))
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
                                    .h(px(pane_height))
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
                                                            .text_size(px(12.0))
                                                            .text_color(secondary)
                                                            .child(if self.saving { "Saving changes…" } else { "Select a catalog skill to assign or remove it. Changes save immediately." }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(tertiary)
                                                    .child(SharedString::from(format!(
                                                        "{} assigned · {catalog_count} in catalog", selected.as_ref().map(|a| a.skill_refs.len()).unwrap_or(0)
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
                                                    .text_size(px(12.0))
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

mod connectors;
pub use connectors::ConnectorsPage;
#[cfg(test)]
use connectors::*;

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
    profile_editing: bool,
    profile_details_open: bool,
    adapt_panel: Option<Entity<agent_builder::AgentBuilderPanel>>,
    adapt_sessions: std::collections::HashMap<String, Entity<agent_builder::AgentBuilderPanel>>,
    adapt_events: Vec<Subscription>,
    capabilities_panel: Option<Entity<agent_capabilities::AgentCapabilitiesPanel>>,
    capabilities_event: Option<Subscription>,
    editor_base: Option<CompanyAgentProjection>,
    removal_open: bool,
    saving: bool,
    save_notice: Option<SharedString>,
    save_error: Option<SharedString>,
    save_task: Option<Task<()>>,
    /// The create form is open (mutually exclusive with `selected`).
    creating: bool,
    name_input: Entity<ComposerInput>,
    /// Delete asks twice: the first click arms, the second calls Company OS.
    delete_armed: bool,
    search_input: Entity<ComposerInput>,
    filter: Option<&'static str>,
    reporting_view: bool,
    work_panel: Option<Entity<agent_work::AgentWorkPanel>>,
    work_panel_event: Option<Subscription>,
    _search_events: Vec<Subscription>,
}

impl gpui::EventEmitter<AgentWorkEvent> for AgentsPage {}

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
            .rounded_full()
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

/// Show the actual company workforce, including custom roles and system principals.
fn gallery_agents(roster: &CompanyAgentsProjection) -> Vec<CompanyAgentProjection> {
    let mut agents = roster.agents.clone();
    agents.sort_by_key(|agent| {
        (
            agent.status != "active",
            agent.sort_order,
            agent.name.to_lowercase(),
        )
    });
    agents
}

fn agent_matches_query(agent: &CompanyAgentProjection, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || [
            agent.name.as_str(),
            agent.role.as_str(),
            agent.title.as_deref().unwrap_or(""),
            agent.briefing.as_deref().unwrap_or(""),
        ]
        .iter()
        .any(|field| field.to_lowercase().contains(&query))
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
        _ => name
            .replace(['_', '-'], " ")
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

impl AgentsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let title_input = cx.new(|cx| ComposerInput::new("Job title", cx));
        let briefing_input = cx.new(|cx| {
            ComposerInput::new(
                "Describe this agent’s responsibilities and how it should work",
                cx,
            )
        });
        let budget_input = cx.new(|cx| ComposerInput::new("e.g. 250.00", cx));
        let name_input = cx.new(|cx| {
            ComposerInput::new("Unique name — letters, digits, underscore or hyphen", cx)
        });
        let search_input =
            cx.new(|cx| ComposerInput::new("Search names, roles or responsibilities", cx));
        let search_events = vec![cx.subscribe(&search_input, |_, _, event, cx| {
            if matches!(event, ComposerInputEvent::Edited) {
                cx.notify();
            }
        })];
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
            profile_editing: false,
            profile_details_open: false,
            adapt_panel: None,
            adapt_sessions: Default::default(),
            adapt_events: Vec::new(),
            capabilities_panel: None,
            capabilities_event: None,
            editor_base: None,
            removal_open: false,
            saving: false,
            save_notice: None,
            save_error: None,
            save_task: None,
            creating: false,
            name_input,
            delete_armed: false,
            search_input,
            filter: None,
            reporting_view: false,
            work_panel: None,
            work_panel_event: None,
            _search_events: search_events,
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
        self.editor_base = Some(agent.clone());
        self.removal_open = false;
        self.adapt_panel = None;
        let capability_state = self.state.clone();
        let capability_agent = agent.clone();
        let capabilities = cx.new(|cx| {
            agent_capabilities::AgentCapabilitiesPanel::new(capability_state, capability_agent, cx)
        });
        self.capabilities_event = Some(cx.subscribe(&capabilities, |page, _, event, cx| {
            let agent_capabilities::AgentCapabilitiesEvent::Updated(updated) = event;
            if let Some(roster) = &mut page.agents {
                if let Some(slot) = roster.agents.iter_mut().find(|slot| {
                    slot.agent_id == updated.agent_id && slot.company_id == updated.company_id
                }) {
                    *slot = updated.clone();
                }
            }
            cx.notify();
        }));
        self.capabilities_panel = Some(capabilities);
        let state = self.state.clone();
        let panel = cx.new(|cx| agent_work::AgentWorkPanel::new(state, agent.agent_id.clone(), cx));
        self.work_panel_event = Some(cx.subscribe(&panel, |_, _, event: &AgentWorkEvent, cx| {
            cx.emit(event.clone());
        }));
        self.work_panel = Some(panel);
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
        self.profile_editing = false;
        self.profile_details_open = false;
        self.save_notice = None;
        self.save_error = None;
        self.creating = false;
        self.delete_armed = false;
        cx.notify();
    }

    fn open_adaptation(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.selected_agent() else {
            return;
        };
        self.open_builder(Some(agent.agent_id), cx);
    }

    fn open_builder(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        let key = agent_id.clone().unwrap_or_else(|| "new-agent".into());
        if let Some(panel) = self.adapt_sessions.get(&key) {
            self.adapt_panel = Some(panel.clone());
        } else {
            let state = self.state.clone();
            let panel = cx.new(|cx| agent_builder::AgentBuilderPanel::new(state, agent_id, cx));
            self.adapt_events
                .push(cx.subscribe(&panel, |page, _, event, cx| {
                    match event {
                        agent_builder::AgentBuilderEvent::Applied(_id) => {
                            page.save_notice = Some("Agent design saved.".into());
                            page.load(cx);
                        }
                        agent_builder::AgentBuilderEvent::Connectors => {
                            cx.emit(AgentWorkEvent::OpenConnectors)
                        }
                        agent_builder::AgentBuilderEvent::Close => page.close_editor(cx),
                    }
                    cx.notify();
                }));
            self.adapt_sessions.insert(key, panel.clone());
            self.adapt_panel = Some(panel);
        }
        self.profile_editing = false;
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.adapt_panel = None;
        self.capabilities_panel = None;
        self.capabilities_event = None;
        self.editor_base = None;
        self.removal_open = false;
        self.work_panel = None;
        self.work_panel_event = None;
        self.reports_open = false;
        self.save_notice = None;
        self.save_error = None;
        self.creating = false;
        self.delete_armed = false;
        cx.notify();
    }

    fn open_create(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.creating = false;
        self.open_builder(None, cx);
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
        let Some(agent) = self
            .editor_base
            .clone()
            .filter(|agent| self.selected.as_deref() == Some(agent.agent_id.as_str()))
        else {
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
            let selected_id = agent.agent_id.clone();
            let reply = async {
                let value = engine.client().call(methods::READ_COMPANY_AGENTS, serde_json::json!({})).await
                    .map_err(|_| "Could not refresh this agent. Your edits are still here.".to_owned())?;
                let current: CompanyAgentsProjection = serde_json::from_value(value)
                    .map_err(|_| "Could not verify this agent. Your edits are still here.".to_owned())?;
                let current = current.agents.into_iter().find(|current| current.agent_id == agent.agent_id && current.company_id == agent.company_id)
                    .ok_or("This agent is no longer available in the company.")?;
                if (params.contains_key("title") && current.title != agent.title)
                    || (params.contains_key("briefing") && current.briefing != agent.briefing)
                    || (params.contains_key("status") && current.status != agent.status)
                    || (params.contains_key("reportsTo") && current.reports_to != agent.reports_to)
                    || (params.contains_key("budgetMonthlyCents") && current.budget_monthly_cents != agent.budget_monthly_cents) {
                    return Err("Settings changed elsewhere. Copy your edits, then reopen the agent before saving.".to_owned());
                }
                let value = engine.client().call(methods::PATCH_COMPANY_AGENT, serde_json::Value::Object(params)).await
                    .map_err(|_| "The save could not be confirmed. Refresh the profile before retrying.".to_owned())?;
                let updated: CompanyAgentProjection = serde_json::from_value(value)
                    .map_err(|_| "The save response could not be verified. Refresh the profile before retrying.".to_owned())?;
                if updated.agent_id != agent.agent_id || updated.company_id != agent.company_id { return Err("The response did not match this agent. Refresh before retrying.".to_owned()); }
                Ok(updated)
            }.await;
            this.update(cx, |page, cx| {
                page.saving = false;
                match reply {
                    Ok(updated) => {
                        if let Some(roster) = page.agents.as_mut()
                            && let Some(slot) = roster
                                .agents
                                .iter_mut()
                                .find(|slot| slot.agent_id == updated.agent_id)
                        {
                            *slot = updated.clone();
                        }
                        if page.selected.as_deref() == Some(selected_id.as_str()) {
                            page.editor_base = Some(updated);
                            page.status_draft = None;
                            page.reports_draft = None;
                            page.save_notice = Some("Changes saved.".into());
                        }
                    }
                    Err(error) => {
                        if page.selected.as_deref() == Some(selected_id.as_str()) {
                            page.save_error = Some(SharedString::from(error));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn revisit(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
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
                    Err(_) => {
                        page.agents = None;
                        page.error = Some("Couldn’t load your team. Refresh to try again.".into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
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
    fn input_well(
        theme: &Theme,
        max_height: f32,
        input: Entity<ComposerInput>,
        cx: &mut gpui::App,
    ) -> AnyElement {
        // Grow from a compact field; reserve tall viewports for actual content.
        input.update(cx, |input, _| {
            input.set_max_content_height(max_height - 14.0)
        });
        let focus_input = input.clone();
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .min_h(px(max_height.min(40.0)))
            .rounded(px(8.0))
            .border_1()
            .border_color(theme.border)
            .bg(theme.input_bg)
            .px(px(8.0))
            .py(px(6.0))
            .overflow_hidden()
            .cursor(gpui::CursorStyle::IBeam)
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                let focus = gpui::Focusable::focus_handle(focus_input.read(cx), cx);
                window.focus(&focus, cx);
            })
            .child(input)
            .into_any_element()
    }

    fn render_editor(
        &mut self,
        agent: &CompanyAgentProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.profile_editing {
            self.render_agent_settings(agent, cx)
        } else {
            self.render_profile(agent, cx)
        }
    }

    fn render_create(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx).clone();
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .max_w(px(740.0))
            .p(px(24.0))
            .rounded(px(12.0))
            .bg(theme.surface_card)
            .text_color(theme.text)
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
                cx,
            )))
            .child(Self::field_label(&theme, "Title"))
            .child(Self::input_well(&theme, 36.0, self.title_input.clone(), cx))
            .child(Self::field_label(&theme, "Responsibilities & instructions"))
            .child(Self::input_well(
                &theme,
                180.0,
                self.briefing_input.clone(),
                cx,
            ))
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
                                "Create agent"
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

mod workforce;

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
            #[cfg(target_os = "macos")]
            let result = if let Ok(mut doc) = result {
                let path = activity.source_path.as_deref().or(doc.path.as_deref()).unwrap_or_default();
                let location = source_location(path);
                if location.path.to_ascii_lowercase().ends_with(".pdf") || doc.mime_type.as_deref()==Some("application/pdf") {
                    let page = location.line.unwrap_or(1);
                    let bytes = doc.content_base64.as_ref().and_then(|s| BASE64.decode(s).ok())
                        .or_else(||doc.content.take().map(String::into_bytes));
                    let text = cx.background_executor().spawn(async move {
                        pdf_text::page_text(bytes?,page)
                    }).await;
                    doc.content = text;
                    doc.mime_type = Some("application/pdf".into());
                    if doc.content.is_none() {
                        Err(format!("Page {page} has no readable text or is unavailable."))
                    } else { Ok(doc) }
                } else { Ok(doc) }
            } else { result };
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
                    .when_some(document.as_ref(), |mut el,doc| {
                        let Some(text)=doc.content.as_deref() else {return el};
                        let location=source_location(activity.source_path.as_deref().or(doc.path.as_deref()).unwrap_or_default());
                        let line=if doc.mime_type.as_deref()==Some("application/pdf") {
                            el=el.child(div().text_size(px(13.)).child(format!("PDF · Page {}",location.line.unwrap_or(1))));
                            location.column
                        } else { location.line };
                        let Some(line)=line else {return el};
                        let excerpt=desk::passage(text,line);
                        el.child(div().rounded(px(8.)).bg(theme.accent.opacity(0.08)).p(px(12.))
                            .text_size(px(13.)).child(if let Some(excerpt)=excerpt {
                                format!("Cited line {line}  ·  {excerpt}")
                            } else { "This line is outside the available source.".to_owned() }))
                    })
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
                methods::READ_COMPANY_WORKSPACE_FILE,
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
        agent_initials, briefing_one_liner, connector_account_needs_attention,
        connector_brand_icon, connector_formats, connector_matches_query, executor_connector_spec,
        format_budget_dollars, format_bytes, is_external_url, markdown_source, native_file_url,
        parse_budget_dollars, read_local_workspace_document,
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
            executor_namespace: None,
            notes: "Code hosting, pull requests, and issues.".into(),
            trigger_kinds: vec!["webhook".into()],
            configured_connectors: 1,
            linked_accounts: 1,
            catalog_tools: 12,
            native_tool_count: 0,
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
    fn connector_brand_marks_follow_provider_identity_with_fallback() {
        let mut github = connector("native_or_mcp");
        assert_eq!(connector_brand_icon(&github), crate::icons::GITHUB_MARK);
        github.key = "google_ads".into();
        github.provider_key = "google_ads".into();
        assert_eq!(connector_brand_icon(&github), crate::icons::GOOGLE_ADS_MARK);
        github.key = "custom".into();
        github.provider_key = "vendor".into();
        assert_eq!(connector_brand_icon(&github), crate::icons::CONNECTOR_MARK);
    }

    #[test]
    fn executor_connect_mapping_is_oauth_only_and_provider_scoped() {
        let mut google_drive = connector("executor_mcp");
        google_drive.key = "google_drive".into();
        google_drive.provider_key = "google_drive".into();
        google_drive.auth_mode = "oauth2".into();
        google_drive.executor_namespace = Some("google_drive".into());
        assert_eq!(
            executor_connector_spec(&google_drive)
                .map(|spec| (spec.integration_slug, spec.tool_namespace)),
            Some(("google_drive".into(), "google_drive".into()))
        );

        let mut microsoft = google_drive.clone();
        microsoft.key = "microsoft_graph".into();
        microsoft.provider_key = "microsoft_graph".into();
        microsoft.executor_namespace = Some("microsoft_mail".into());
        assert_eq!(
            executor_connector_spec(&microsoft)
                .map(|spec| (spec.integration_slug, spec.tool_namespace)),
            Some(("microsoft_mail".into(), "microsoft_mail".into()))
        );

        let mut gmail = google_drive.clone();
        gmail.key = "gmail_business".into();
        gmail.provider_key = "gmail".into();
        gmail.executor_namespace = Some("google_gmail".into());
        assert_eq!(
            executor_connector_spec(&gmail)
                .map(|spec| (spec.integration_slug, spec.tool_namespace)),
            Some(("google_gmail".into(), "google_gmail".into()))
        );

        let mut youtube = google_drive.clone();
        youtube.key = "youtube".into();
        youtube.provider_key = "youtube".into();
        youtube.executor_namespace = Some("google_youtube_data".into());
        assert_eq!(
            executor_connector_spec(&youtube)
                .map(|spec| (spec.integration_slug, spec.tool_namespace)),
            Some(("google_youtube_data".into(), "google_youtube_data".into()))
        );

        microsoft.auth_mode = "bearer".into();
        assert!(executor_connector_spec(&microsoft).is_none());
    }

    #[test]
    fn connection_handoff_url_is_provider_scoped_without_credentials() {
        assert_eq!(
            super::company_console_connection_url_for_base(
                "http://127.0.0.1:3050/",
                "github/primary"
            ),
            "http://127.0.0.1:3050/workspace/credentials?tab=integrations&connector=github%2Fprimary"
        );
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
            resolve_workspace_link("contract.pdf#page=3&line=8", Some(Path::new("leases"))),
            Some("leases/contract.pdf:3:8".into())
        );
        assert_eq!(
            resolve_workspace_link("brief.md#L5", Some(Path::new("work"))),
            Some("work/brief.md:5".into())
        );
        assert_eq!(
            resolve_workspace_link("notes/result.md", Some(Path::new("docs"))),
            Some("docs/notes/result.md".into())
        );
        let (link, root) = if cfg!(windows) {
            ("file:///C:/workspace/docs/result%20final.md", r"C:\workspace")
        } else {
            ("file:///workspace/docs/result%20final.md", "/workspace")
        };
        assert_eq!(
            resolve_workspace_link(link, Some(Path::new(root))),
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
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(!uri.contains("%5C") && !uri.contains("%3A"), "{uri}");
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

    #[gpui::test]
    fn tapping_a_bot_asks_the_shell_for_a_local_chat(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(crate::theme::Theme::default());
        });
        let window = cx.add_window(|_, cx| {
            let state = cx.new(|_| crate::state::AppState::new());
            let composer = cx.new(|cx| crate::composer::Composer::new(state.clone(), cx));
            super::CompanyHomePage::new(state, composer, cx)
        });
        let home = window.root(cx).unwrap();
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        let _subscription = cx.update(|cx| {
            cx.subscribe(&home, move |_, event: &super::CompanyHomeEvent, _| {
                if let super::CompanyHomeEvent::ChatWithBot(seed) = event {
                    sink.borrow_mut().push(seed.handle.clone());
                }
            })
        });
        let panel = window
            .update(cx, |page, _, cx| {
                page.select_home_tab("home-bots-tab", cx);
                page.bots_panel.clone().expect("Bots panel is created")
            })
            .unwrap();

        panel.update(cx, |_, cx| {
            cx.emit(super::agent_groups::CompanyAgentGroupsEvent::ChatWithBot(
                super::BotChatSeed {
                    agent_id: "a-2".into(),
                    name: "Hermes".into(),
                    handle: "@hermes".into(),
                    title: None,
                    briefing: None,
                },
            ));
        });
        cx.run_until_parked();

        assert_eq!(
            *seen.borrow(),
            ["@hermes"],
            "a bot tap must become a local chat request, not a server room"
        );
    }

    #[gpui::test]
    fn closing_bots_returns_to_home(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(crate::theme::Theme::default());
        });
        let window = cx.add_window(|_, cx| {
            let state = cx.new(|_| crate::state::AppState::new());
            let composer = cx.new(|cx| crate::composer::Composer::new(state.clone(), cx));
            super::CompanyHomePage::new(state, composer, cx)
        });
        let panel = window
            .update(cx, |page, _, cx| {
                page.select_home_tab("home-bots-tab", cx);
                page.bots_panel.clone().expect("Bots panel is created")
            })
            .unwrap();

        panel.update(cx, |_, cx| {
            cx.emit(super::agent_groups::CompanyAgentGroupsEvent::Close);
        });
        cx.run_until_parked();

        window
            .update(cx, |page, _, _| {
                assert_eq!(page.bots_section(), None, "closing Bots returns to Home");
            })
            .unwrap();
    }

    #[gpui::test]
    fn the_bots_bottom_bar_switches_pages_without_leaving_bots(cx: &mut gpui::TestAppContext) {
        use super::agent_groups::BotsSection;
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(crate::theme::Theme::default());
        });
        let (home, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| crate::state::AppState::new());
            let composer = cx.new(|cx| crate::composer::Composer::new(state.clone(), cx));
            let mut page = super::CompanyHomePage::new(state, composer, cx);
            page.select_home_tab("home-bots-tab", cx);
            page
        });
        let left_home = std::rc::Rc::new(std::cell::Cell::new(false));
        let sink = left_home.clone();
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&home, move |_, event: &super::CompanyHomeEvent, _| {
                if matches!(event, super::CompanyHomeEvent::OpenModelChat) {
                    sink.set(true);
                }
            })
        });

        for (button, section) in [
            ("bots-home-nav-tasks", BotsSection::Tasks),
            ("bots-home-nav-agentchat", BotsSection::AgentChat),
            ("bots-home-nav-sessions", BotsSection::Sessions),
            ("bots-home-nav-bots", BotsSection::Bots),
        ] {
            cx.update(|window, cx| window.draw(cx).clear());
            let bounds = cx
                .debug_bounds(button)
                .unwrap_or_else(|| panic!("{button} is on screen"));
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            home.update(cx, |page, _| {
                assert_eq!(
                    page.bots_section(),
                    Some(section),
                    "{button} must switch the page inside Bots"
                );
            });
        }
        assert!(
            !left_home.get(),
            "only the compose button may open a new chat"
        );

        cx.update(|window, cx| window.draw(cx).clear());
        let compose = cx.debug_bounds("bots-home-nav-compose").unwrap();
        cx.simulate_click(compose.center(), gpui::Modifiers::default());
        assert!(left_home.get(), "compose starts a new chat");
    }
}
