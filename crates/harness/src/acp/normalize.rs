//! ACP `session/update` → [`AgentEvent`] mapping (protocol v1, the line the
//! claude/codex adapters and Grok Build speak today).
//!
//! Tolerant by construction, like the codex normalizer: decoded from raw
//! [`Value`]s, unknown `sessionUpdate` kinds and content types map to nothing,
//! and missing fields degrade to empty strings rather than errors. Wire shapes
//! verified against `agent-client-protocol-schema` 1.3.0 (`SessionUpdate` is
//! tagged `sessionUpdate`/snake_case; structs are camelCase; tool kinds and
//! statuses are snake_case).

use serde_json::Value;
use zeron_proto::{AgentEvent, SlashCommand, TodoItem, TodoStatus, ToolCall, ToolDiff};

/// Byte cap applied to tool output text at the harness boundary. The doc-side
/// fold applies its own (smaller) cap before anything persists; this one only
/// bounds what crosses the event stream.
pub(crate) const OUTPUT_CAP: usize = 16 * 1024;

/// Byte cap for each side of an inline diff crossing the event stream.
pub(crate) const DIFF_TEXT_CAP: usize = 64 * 1024;

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// Truncate on a char boundary, marking the cut so the UI can say "truncated".
pub(crate) fn cap_text(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_owned();
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_owned();
    out.push_str("\n… [truncated]");
    out
}

/// The text of a `ContentBlock` (`{type: "text", text}`); non-text blocks
/// (image, audio, resource, resource_link) render as nothing.
fn content_block_text(block: &Value) -> Option<&str> {
    (block.get("type").and_then(Value::as_str) == Some("text"))
        .then(|| block.get("text").and_then(Value::as_str))
        .flatten()
}

/// A `ContentChunk`'s streamed text (`{content: {type: "text", ...}}`).
pub(crate) fn chunk_text(update: &Value) -> Option<String> {
    let text = content_block_text(update.get("content")?)?;
    (!text.is_empty()).then(|| text.to_owned())
}

/// Joined text of a tool call's `content` array, capped; `None` when empty.
fn tool_output(update: &Value) -> Option<String> {
    let parts: Vec<&str> = update
        .get("content")?
        .as_array()?
        .iter()
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("content"))
        .filter_map(|c| content_block_text(c.get("content")?))
        .filter(|t| !t.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(cap_text(&parts.join("\n"), OUTPUT_CAP))
}

/// First `{type: "diff"}` entry of a tool call's `content` array.
fn tool_diff(update: &Value) -> Option<ToolDiff> {
    let diff = update
        .get("content")?
        .as_array()?
        .iter()
        .find(|c| c.get("type").and_then(Value::as_str) == Some("diff"))?;
    let path = str_field(diff, "path");
    if path.is_empty() {
        return None;
    }
    Some(ToolDiff {
        path,
        old_text: diff
            .get("oldText")
            .and_then(Value::as_str)
            .map(|t| cap_text(t, DIFF_TEXT_CAP)),
        new_text: cap_text(
            diff.get("newText").and_then(Value::as_str).unwrap_or(""),
            DIFF_TEXT_CAP,
        ),
    })
}

/// The grok-native tool name stamped on a tool call's `_meta` (`x.ai/tool`,
/// present on every grok tool_call — verified live, 1.0.4).
pub(crate) fn xai_tool_name(update: &Value) -> Option<&str> {
    update.get("_meta")?.get("x.ai/tool")?.get("name")?.as_str()
}

/// First location path (`locations: [{path, line?}]`), for read/edit calls.
fn first_location(update: &Value) -> Option<String> {
    let path = update.get("locations")?.as_array()?.first()?.get("path")?;
    path.as_str().filter(|p| !p.is_empty()).map(str::to_owned)
}

/// Cursor (and similar ACP agents) put a human summary in `title` — generic
/// labels ("Read File", "grep") before args arrive, or a markdown-wrapped
/// command (`` `ls -la` `` with inner backticks escaped as `\``). Those are
/// display strings, not typed arguments; using them as path/pattern/command
/// dumps the label (and its escapes) into the transcript chip.
fn is_placeholder_title(title: &str) -> bool {
    matches!(
        title.trim(),
        "grep"
            | "Find"
            | "Terminal"
            | "Read File"
            | "Edit File"
            | "Delete File"
            | "Web Search"
            | "Web Fetch"
            | "Codebase Search"
            | "Read TODOs"
            | "Update TODOs"
            | "Read Lints"
            | "Task: Subagent task"
            | "Subagent task"
            | "List MCP Resources"
            | "Fetch MCP Resource"
    )
}

/// Unwrap a single markdown code span used as an ACP exec title.
fn unwrap_command_title(title: &str) -> Option<String> {
    let inner = title.trim().strip_prefix('`')?.strip_suffix('`')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'`') {
            chars.next();
            out.push('`');
        } else {
            out.push(c);
        }
    }
    let out = out.trim();
    if out.is_empty() || is_placeholder_title(out) {
        None
    } else {
        Some(out.to_owned())
    }
}

/// Descriptions agents send in place of a real one (cursor's fixed label, or
/// the bare tool name before arguments arrive).
fn is_placeholder_task_description(text: &str) -> bool {
    matches!(
        text.trim(),
        "" | "Task" | "Subagent task" | "Task: Subagent task"
    )
}

/// Split a task-shaped title into its agent type and description:
/// `"Task"` → `(None, None)`, `"Task: find X"` → `(None, "find X")`,
/// `"Task(Explore): find X"` → `("Explore", "find X")`. `None` when the title
/// is not task-shaped at all.
fn split_task_title(title: &str) -> Option<(Option<String>, Option<String>)> {
    let rest = title.trim().strip_prefix("Task")?;
    let (kind, rest) = match rest.strip_prefix('(') {
        Some(after) => {
            let (inner, after) = after.split_once(')')?;
            let inner = inner.trim();
            ((!inner.is_empty()).then(|| inner.to_owned()), after)
        }
        None => (None, rest),
    };
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim();
    // "Taskmaster" is not a task title — the remainder must be empty or have
    // been separated from the keyword.
    if !rest.is_empty() && !title.trim()[4..].starts_with([':', '(', ' ']) {
        return None;
    }
    Some((
        kind,
        (!is_placeholder_task_description(rest)).then(|| rest.to_owned()),
    ))
}

/// Recognize a SUBAGENT dispatch — the agent delegating a slice of work to a
/// nested agent that runs its own tool loop. ACP has no typed shape for it, so
/// this reads the markers the adapters actually emit, in falling order of
/// confidence:
///
/// 1. `rawInput._toolName` naming the tool outright (cursor-agent);
/// 2. a `subagent_type` / `subagentType` field — Claude's Task input always
///    carries one, and no other tool input has that key;
/// 3. a task-shaped `title` (`"Task"`, `"Task: …"`, `"Task(Explore): …"`);
/// 4. `description` + `prompt` together, the shape the remaining adapters
///    share when they pass the tool input through verbatim.
///
/// Markers 2-4 are only honoured on an UNTYPED call: a call that already
/// declares itself an exec/read/edit/search/fetch is that tool, whatever its
/// arguments look like. Only marker 1 outranks the declared kind, because it
/// names the tool rather than inferring it.
fn task_call(update: &Value) -> Option<ToolCall> {
    // Grok's spawn_subagent has its own chip naming ("Agent: {description}")
    // that its subagent tab and disk-transcript tail key on.
    if xai_tool_name(update) == Some("spawn_subagent") {
        return None;
    }
    let raw = update.get("rawInput").filter(|v| !v.is_null());
    let field = |key: &str| -> Option<String> {
        raw.and_then(|r| r.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let title = str_field(update, "title");
    let titled = split_task_title(&title);
    let subagent_type = field("subagent_type")
        .or_else(|| field("subagentType"))
        .or_else(|| titled.as_ref().and_then(|(kind, _)| kind.clone()));
    let description = field("description").filter(|d| !is_placeholder_task_description(d));
    let prompt = field("prompt");
    let named_task = field("_toolName").is_some_and(|name| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "task" | "agent" | "subagent" | "dispatch_agent"
        )
    });
    // opencode's `task` tool carries the same description/prompt/subagent_type
    // input as Claude's Task, but titles the call with the bare description.
    // Leave it to the opencode arm in `typed_call`, which names it
    // "Agent: {description}" so `ToolCall::is_subagent_spawn` binds it and
    // its completion frame keeps the same chip.
    if !named_task
        && titled.is_none()
        && field("subagent_type").is_some()
        && field("prompt").is_some()
    {
        return None;
    }
    let untyped = !matches!(
        update
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("other"),
        "execute" | "read" | "edit" | "delete" | "move" | "search" | "fetch"
    );
    let inferred =
        subagent_type.is_some() || titled.is_some() || (description.is_some() && prompt.is_some());
    if !named_task && !(untyped && inferred) {
        return None;
    }
    Some(ToolCall::Task {
        description: description
            .or_else(|| titled.and_then(|(_, description)| description))
            .unwrap_or_else(|| "Subagent task".to_owned()),
        subagent_type,
        prompt,
    })
}

fn arg_from_title(title: &str) -> Option<String> {
    let t = title.trim();
    if t.is_empty() || is_placeholder_title(t) {
        None
    } else {
        Some(t.to_owned())
    }
}

/// Recognize the provider-neutral MCP envelope emitted by ACP adapters that
/// do not use a dedicated `kind`. Codex ACP currently reports dynamic MCP
/// calls as `kind: "other"` with `{server, tool, arguments}` in `rawInput`.
/// Pi emits either its MCP proxy as `{tool, args}` or a cached direct Company
/// OS tool as `title: "company_os_*"` with the tool arguments in `rawInput`.
/// Keeping this shape typed is not cosmetic: Company OS turn receipts only
/// count typed MCP calls, so degrading it to `Unknown` would lose otherwise
/// valid tool evidence.
fn mcp_call(update: &Value) -> Option<ToolCall> {
    let raw = update.get("rawInput")?.as_object()?;
    let string = |key: &str| {
        raw.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let title = str_field(update, "title");
    let proxy_tool = string("tool");
    let xdev = string("path").and_then(|path| {
        let suffix = path.strip_prefix("xd://mcp__company_os_")?;
        if suffix.is_empty()
            || !suffix
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        {
            return None;
        }
        let input = raw
            .get("content")
            .and_then(Value::as_str)
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .filter(Value::is_object)?;
        Some((format!("company_os_{suffix}"), input))
    });
    let omp_tool = title
        .strip_prefix("mcp__company_os_")
        .filter(|suffix| {
            !suffix.is_empty()
                && suffix
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        })
        .map(|suffix| format!("company_os_{suffix}"));
    let tool = proxy_tool
        .clone()
        .or_else(|| xdev.as_ref().map(|(tool, _)| tool.clone()))
        .or(omp_tool)
        .or_else(|| title.starts_with("company_os_").then(|| title.clone()))?;
    let server = string("server").or_else(|| {
        tool.starts_with("company_os_")
            .then(|| "company-os".to_owned())
    })?;
    let input = if let Some((_, input)) = xdev {
        Some(input)
    } else if proxy_tool.is_some() {
        raw.get("arguments")
            .or_else(|| raw.get("input"))
            .cloned()
            .or_else(|| {
                raw.get("args")
                    .and_then(Value::as_str)
                    .and_then(|value| serde_json::from_str(value).ok())
            })
    } else {
        Some(Value::Object(raw.clone()))
    };
    let input = input.and_then(|value| match value {
        Value::Null => None,
        Value::Object(ref fields) if fields.is_empty() => None,
        value => Some(value),
    });
    Some(ToolCall::Mcp {
        server,
        tool,
        input,
    })
}

/// Reduce an ACP tool call (kind + title + rawInput + locations + diff
/// content) to the typed [`ToolCall`] zeron renders. Best-effort: agents vary
/// in how much structure they put in `rawInput`, so every arm has a fallback.
/// Title is only used when it looks like a real arg — never a placeholder
/// label or markdown-escaped summary.
fn typed_call(update: &Value) -> ToolCall {
    // Subagent dispatches are recognized before the kind match: they are the
    // one call whose identity does not follow from `kind` (adapters file them
    // under "other"/"think"/nothing at all).
    if let Some(task) = task_call(update) {
        return task;
    }
    if let Some(mcp) = mcp_call(update) {
        return mcp;
    }
    let kind = update
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("other");
    let title = str_field(update, "title");
    let raw = update.get("rawInput").filter(|v| !v.is_null());
    let raw_str = |key: &str| -> Option<String> {
        raw.and_then(|r| r.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let patch_paths = || {
        let input = ["text", "patch", "input", "content"]
            .into_iter()
            .find_map(&raw_str)?;
        let mut paths = Vec::new();
        for line in input.lines().map(str::trim) {
            let path = ["*** Add File: ", "*** Delete File: ", "*** Update File: "]
                .into_iter()
                .find_map(|prefix| line.strip_prefix(prefix))
                .or_else(|| {
                    line.strip_prefix('[')
                        .and_then(|path| path.strip_suffix(']'))
                });
            let Some(path) = path.map(str::trim).filter(|path| !path.is_empty()) else {
                continue;
            };
            if !paths.iter().any(|known| known == path) {
                paths.push(path.to_owned());
            }
        }
        Some(paths)
    };
    match kind {
        "execute" => ToolCall::Exec {
            command: raw_str("command")
                .or_else(|| unwrap_command_title(&title))
                .or_else(|| arg_from_title(&title))
                .unwrap_or_default(),
        },
        "read" => ToolCall::ReadFile {
            path: raw_str("path")
                .or_else(|| raw_str("file_path"))
                .or_else(|| raw_str("filePath"))
                .or_else(|| first_location(update))
                .or_else(|| arg_from_title(&title))
                .unwrap_or_default(),
        },
        "edit" | "delete" | "move" => {
            // A diff pins down the file and shape; otherwise fall back to the
            // location/rawInput path with unknown content.
            if let Some(diff) = tool_diff(update) {
                if diff.old_text.is_none() {
                    ToolCall::WriteFile {
                        path: diff.path,
                        content: None,
                    }
                } else {
                    ToolCall::EditFile {
                        path: diff.path,
                        old_string: None,
                        new_string: None,
                    }
                }
            } else {
                let direct_path = raw_str("path")
                    .or_else(|| raw_str("file_path"))
                    .or_else(|| raw_str("filePath"))
                    .or_else(|| first_location(update));
                match direct_path {
                    Some(path) if kind == "edit" => ToolCall::EditFile {
                        path,
                        old_string: None,
                        new_string: None,
                    },
                    Some(path) => ToolCall::ApplyPatch {
                        path: Some(path),
                        paths: Vec::new(),
                    },
                    None => {
                        let paths = patch_paths().unwrap_or_default();
                        if kind == "edit" && paths.len() == 1 {
                            ToolCall::EditFile {
                                path: paths[0].clone(),
                                old_string: None,
                                new_string: None,
                            }
                        } else {
                            ToolCall::ApplyPatch { path: None, paths }
                        }
                    }
                }
            }
        }
        "search" => {
            // Cursor web search is kind "search" + rawInput.searchTerm; grep
            // / glob / codebase search use pattern or query.
            if let Some(query) = raw_str("searchTerm") {
                ToolCall::WebSearch { query }
            } else {
                ToolCall::Search {
                    pattern: raw_str("pattern")
                        .or_else(|| raw_str("globPattern"))
                        .or_else(|| raw_str("query"))
                        .or_else(|| arg_from_title(&title))
                        .unwrap_or_default(),
                    path: raw_str("path"),
                }
            }
        }
        "fetch" => match raw_str("url") {
            Some(url) => ToolCall::WebFetch { url, prompt: None },
            None => ToolCall::WebSearch {
                query: raw_str("searchTerm")
                    .or_else(|| raw_str("query"))
                    .or_else(|| arg_from_title(&title))
                    .unwrap_or_default(),
            },
        },
        // Kindless (or unknown-kind) update carrying a diff: an edit in all
        // but name — some agents only attach the diff on the completion
        // update without repeating the kind.
        _ if tool_diff(update).is_some() => {
            let diff = tool_diff(update).expect("guarded");
            if diff.old_text.is_none() {
                ToolCall::WriteFile {
                    path: diff.path,
                    content: None,
                }
            } else {
                ToolCall::EditFile {
                    path: diff.path,
                    old_string: None,
                    new_string: None,
                }
            }
        }
        // Grok's subagent spawn: name the chip — and the subagent tab it
        // opens — after the task, matching the claude driver's "Agent: {d}"
        // (the bare tool name says nothing in a tab strip).
        _ if xai_tool_name(update) == Some("spawn_subagent") => ToolCall::Unknown {
            name: raw_str("description")
                .map(|d| format!("Agent: {d}"))
                .unwrap_or_else(|| "Agent".into()),
            input: raw.cloned(),
        },
        // Devin's run_subagent tool uses a coarse ACP kind; its private meta
        // field is the stable identity across pending/in-progress frames.
        _ if update
            .get("_meta")
            .and_then(|m| m.get("cognition.ai/inferenceToolName"))
            .and_then(Value::as_str)
            == Some("run_subagent") =>
        {
            ToolCall::Unknown {
                name: raw_str("title")
                    .map(|d| format!("Agent: {d}"))
                    .unwrap_or_else(|| "Agent".into()),
                input: raw.cloned(),
            }
        }
        // opencode's subagent spawn (`task` tool — rawInput carries
        // description/prompt/subagent_type): same naming as grok's, so the
        // chip and its subagent tab say what the agent is doing.
        _ if raw.is_some_and(|r| r.get("subagent_type").is_some() && r.get("prompt").is_some()) => {
            ToolCall::Unknown {
                name: raw_str("description")
                    .map(|d| format!("Agent: {d}"))
                    .unwrap_or_else(|| "Agent".into()),
                input: raw.cloned(),
            }
        }
        // Its completion drops rawInput but keeps a title (the description),
        // which would re-type the chip to a bare Unknown and cost it the
        // Agent icon/label. The rawOutput metadata (child + parent session
        // ids) still marks the spawn — keep the naming.
        _ if update
            .get("rawOutput")
            .and_then(|r| r.get("metadata"))
            .is_some_and(|m| {
                m.get("sessionId").is_some() && m.get("parentSessionId").is_some()
            }) =>
        {
            ToolCall::Unknown {
                name: if title.is_empty() {
                    "Agent".into()
                } else {
                    format!("Agent: {title}")
                },
                input: raw.cloned(),
            }
        }
        _ if raw_str("_toolName").as_deref() == Some("task") => ToolCall::Unknown {
            name: raw_str("description")
                .filter(|d| d != "Subagent task")
                .map(|d| format!("Task: {d}"))
                .or_else(|| arg_from_title(&title))
                .unwrap_or_else(|| {
                    if title.is_empty() {
                        "Task".into()
                    } else {
                        title
                    }
                }),
            input: raw.cloned(),
        },
        _ => ToolCall::Unknown {
            name: if title.is_empty() { kind.into() } else { title },
            input: raw.cloned(),
        },
    }
}

/// Map one `session/update` payload's `update` object to events.
/// Message/thought chunks are handled here too (unlike codex, ACP has no
/// separate delta channel).
pub(crate) fn map_update(update: &Value) -> Vec<AgentEvent> {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    match kind {
        "agent_message_chunk" => chunk_text(update)
            .map(|text| vec![AgentEvent::TextDelta { text }])
            .unwrap_or_default(),
        "agent_thought_chunk" => chunk_text(update)
            .map(|text| vec![AgentEvent::ReasoningDelta { text }])
            .unwrap_or_default(),
        // Replayed history on session/load is filtered by the session loop
        // before this map; a live user chunk is our own prompt echoed back.
        "user_message_chunk" => Vec::new(),
        "tool_call" => {
            let id = str_field(update, "toolCallId");
            let mut events = vec![AgentEvent::ToolCall {
                id: id.clone(),
                call: typed_call(update),
            }];
            // Some agents send a single terminal-status `tool_call` with the
            // result inline instead of a follow-up update.
            if let Some(resolved) = resolved_result(update, id) {
                events.push(resolved);
            }
            events
        }
        "tool_call_update" => {
            let id = str_field(update, "toolCallId");
            let mut events = Vec::new();
            // Refresh the call only when the update carries new SHAPE — kind,
            // title, rawInput, or a diff. Result-only content (output text)
            // must not re-type the call: a kindless completion update would
            // clobber the opening call's `Exec` into `Unknown`.
            if update.get("kind").is_some()
                || update.get("title").is_some()
                || update.get("rawInput").is_some()
                || tool_diff(update).is_some()
            {
                events.push(AgentEvent::ToolCall {
                    id: id.clone(),
                    call: typed_call(update),
                });
            }
            if let Some(resolved) = resolved_result(update, id) {
                events.push(resolved);
            }
            events
        }
        "plan" => {
            let items = update
                .get("entries")
                .and_then(Value::as_array)
                .map(|a| a.as_slice())
                .unwrap_or_default()
                .iter()
                .map(|e| {
                    TodoItem::new(
                        str_field(e, "content"),
                        TodoStatus::parse(e.get("status").and_then(Value::as_str).unwrap_or("")),
                    )
                })
                .collect();
            // The plan has no wire id; a stable synthetic id makes every
            // update refresh the same chip (fold refreshes in place by id).
            vec![
                AgentEvent::ToolCall {
                    id: zeron_proto::LIVE_PLAN_TOOL_ID.into(),
                    call: ToolCall::Todo { items },
                },
                AgentEvent::ToolResult {
                    id: zeron_proto::LIVE_PLAN_TOOL_ID.into(),
                    is_error: false,
                    output: None,
                    diff: None,
                },
            ]
        }
        "available_commands_update" => {
            let commands = parse_commands(update.get("availableCommands"));
            vec![AgentEvent::AvailableCommands { commands }]
        }
        // `used`/`size` is a CONTEXT-WINDOW gauge, not per-turn input/output
        // tokens: mapping it to `Usage` would corrupt the rate-limit probes,
        // which is why it mapped to nothing until `ContextWindow` existed to
        // carry it honestly. Frames without both numbers still map to nothing.
        // One frame feeds both gauges: the session-row context window (both
        // numbers required) and the transcript's context usage, where a
        // missing field preserves the previous measurement.
        "usage_update" => context_window_event(update)
            .into_iter()
            .chain(context_usage_event(update))
            .collect(),
        "current_mode_update" | "config_option_update" | "session_info_update" => Vec::new(),
        _ => Vec::new(),
    }
}

/// The context-window gauge carried by `usage_update`: `used` tokens against
/// the model's `size`. Both are required — a numerator with no denominator
/// cannot be drawn, and a zero window would divide by nothing. `used` is NOT
/// clamped here: a provider reporting more than the window (it happens across
/// a compaction boundary) is real data, and the display layer decides how to
/// draw it.
fn context_window_event(update: &Value) -> Option<AgentEvent> {
    let used_tokens = update.get("used")?.as_u64()?;
    let window_tokens = update.get("size")?.as_u64().filter(|size| *size > 0)?;
    Some(AgentEvent::ContextWindow {
        used_tokens,
        window_tokens,
    })
}

/// The transcript context-usage measurement carried by `usage_update`.
fn context_usage_event(update: &Value) -> Option<AgentEvent> {
    let tokens = update.get("used").and_then(Value::as_u64);
    let window = ["max", "limit", "size", "contextWindow", "context_window"]
        .iter()
        .find_map(|key| update.get(*key).and_then(Value::as_u64))
        .filter(|n| *n > 0);
    (tokens.is_some() || window.is_some()).then_some(AgentEvent::ContextUsage { tokens, window })
}

/// A terminal `status` on a tool_call/tool_call_update resolves the call:
/// `completed`/`failed` → ToolResult with capped output + inline diff.
fn resolved_result(update: &Value, id: String) -> Option<AgentEvent> {
    let status = update.get("status").and_then(Value::as_str)?;
    let is_error = match status {
        "completed" => false,
        "failed" => true,
        _ => return None,
    };
    Some(AgentEvent::ToolResult {
        id,
        is_error,
        output: tool_output(update),
        diff: tool_diff(update),
    })
}

/// Decode an `availableCommands` array (`{name, description, input: {hint}}`).
pub(crate) fn parse_commands(value: Option<&Value>) -> Vec<SlashCommand> {
    value
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|c| {
            let name = str_field(c, "name");
            (!name.is_empty()).then(|| SlashCommand {
                name,
                description: str_field(c, "description"),
                input_hint: c
                    .get("input")
                    .and_then(|i| i.get("hint"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// `session/request_permission` options (`{optionId, name, kind}`) → the
/// preferred auto-approve choice: `allow_always` > `allow_once` > first.
pub(crate) fn preferred_allow_option(options: &[Value]) -> Option<String> {
    let by_kind = |kind: &str| {
        options
            .iter()
            .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
    };
    by_kind("allow_always")
        .or_else(|| by_kind("allow_once"))
        .or_else(|| options.first())
        .map(|o| str_field(o, "optionId"))
        .filter(|id| !id.is_empty())
}

pub(crate) fn cursor_todo_events(params: &Value, chip_id: &str) -> Vec<AgentEvent> {
    let Some(todos) = params.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    let items = todos
        .iter()
        .map(|t| {
            TodoItem::new(
                str_field(t, "content"),
                TodoStatus::parse(t.get("status").and_then(Value::as_str).unwrap_or("")),
            )
        })
        .collect();
    vec![
        AgentEvent::ToolCall {
            id: chip_id.to_owned(),
            call: ToolCall::Todo { items },
        },
        AgentEvent::ToolResult {
            id: chip_id.to_owned(),
            is_error: false,
            output: None,
            diff: None,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn message_and_thought_chunks_map_to_deltas() {
        let update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hello" },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::TextDelta {
                text: "hello".into()
            }]
        );
        let thought = json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "hmm" },
        });
        assert_eq!(
            map_update(&thought),
            vec![AgentEvent::ReasoningDelta { text: "hmm".into() }]
        );
        // Non-text blocks render as nothing.
        let image = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "image", "data": "...", "mimeType": "image/png" },
        });
        assert_eq!(map_update(&image), Vec::new());
    }

    #[test]
    fn execute_tool_call_with_terminal_status_resolves_inline() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "ls -la",
            "kind": "execute",
            "status": "completed",
            "rawInput": { "command": "ls -la" },
            "content": [
                { "type": "content", "content": { "type": "text", "text": "total 0" } },
            ],
        });
        assert_eq!(
            map_update(&update),
            vec![
                AgentEvent::ToolCall {
                    id: "t1".into(),
                    call: ToolCall::Exec {
                        command: "ls -la".into()
                    },
                },
                AgentEvent::ToolResult {
                    id: "t1".into(),
                    is_error: false,
                    output: Some("total 0".into()),
                    diff: None,
                },
            ]
        );
    }

    #[test]
    fn edit_with_diff_content_maps_to_edit_file_and_carries_diff() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t2",
            "kind": "edit",
            "status": "completed",
            "content": [{
                "type": "diff",
                "path": "/w/src/main.rs",
                "oldText": "fn old() {}",
                "newText": "fn new() {}",
            }],
        });
        let events = map_update(&update);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            AgentEvent::ToolCall {
                id: "t2".into(),
                call: ToolCall::EditFile {
                    path: "/w/src/main.rs".into(),
                    old_string: None,
                    new_string: None,
                },
            }
        );
        assert_eq!(
            events[1],
            AgentEvent::ToolResult {
                id: "t2".into(),
                is_error: false,
                output: None,
                diff: Some(ToolDiff {
                    path: "/w/src/main.rs".into(),
                    old_text: Some("fn old() {}".into()),
                    new_text: "fn new() {}".into(),
                }),
            }
        );
    }

    #[test]
    fn pathless_patch_recovers_the_file_from_omp_patch_input() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "patch-1",
            "title": "Patch workspace",
            "kind": "edit",
            "rawInput": {
                "patch": "*** Begin Patch\n*** Update File: src/company_os/adapter_protocol.rs\n@@\n-old\n+new\n*** End Patch"
            }
        });

        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "patch-1".into(),
                call: ToolCall::EditFile {
                    path: "src/company_os/adapter_protocol.rs".into(),
                    old_string: None,
                    new_string: None,
                },
            }]
        );
    }

    #[test]
    fn multi_file_omp_patch_retains_every_file_for_display() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "patch-many",
            "title": "Patch workspace",
            "kind": "edit",
            "rawInput": {
                "text": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-a\n+A\n*** Update File: src/b.rs\n@@\n-b\n+B\n*** End Patch"
            }
        });

        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "patch-many".into(),
                call: ToolCall::ApplyPatch {
                    path: None,
                    paths: vec!["src/a.rs".into(), "src/b.rs".into()],
                },
            }]
        );
    }

    #[test]
    fn omp_row_edit_recovers_the_bracketed_file_header() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "row-edit",
            "title": "Patch workspace",
            "kind": "edit",
            "rawInput": {
                "text": "[services/claude-harness/src/company_runner.ts]\nold text\nnew text"
            }
        });

        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "row-edit".into(),
                call: ToolCall::EditFile {
                    path: "services/claude-harness/src/company_runner.ts".into(),
                    old_string: None,
                    new_string: None,
                },
            }]
        );
    }

    #[test]
    fn new_file_diff_maps_to_write_file() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t3",
            "kind": "edit",
            "content": [{ "type": "diff", "path": "/w/new.rs", "newText": "x" }],
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t3".into(),
                call: ToolCall::WriteFile {
                    path: "/w/new.rs".into(),
                    content: None
                },
            }]
        );
    }

    #[test]
    fn status_only_update_resolves_without_refreshing_call() {
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t4",
            "status": "failed",
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolResult {
                id: "t4".into(),
                is_error: true,
                output: None,
                diff: None,
            }]
        );
    }

    #[test]
    fn plan_maps_to_stable_todo_chip() {
        let update = json!({
            "sessionUpdate": "plan",
            "entries": [
                { "content": "read code", "priority": "high", "status": "completed" },
                { "content": "write fix", "priority": "high", "status": "in_progress" },
            ],
        });
        let events = map_update(&update);
        assert_eq!(
            events[0],
            AgentEvent::ToolCall {
                id: zeron_proto::LIVE_PLAN_TOOL_ID.into(),
                call: ToolCall::Todo {
                    items: vec![
                        TodoItem::new("read code", TodoStatus::Completed),
                        TodoItem::new("write fix", TodoStatus::InProgress),
                    ]
                },
            }
        );
    }

    #[test]
    fn available_commands_parse_with_hint() {
        let update = json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                { "name": "compact", "description": "Compact the session" },
                { "name": "goal", "description": "Set a goal", "input": { "hint": "the goal" } },
                { "description": "nameless is dropped" },
            ],
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::AvailableCommands {
                commands: vec![
                    SlashCommand {
                        name: "compact".into(),
                        description: "Compact the session".into(),
                        input_hint: None,
                    },
                    SlashCommand {
                        name: "goal".into(),
                        description: "Set a goal".into(),
                        input_hint: Some("the goal".into()),
                    },
                ]
            }]
        );
    }

    #[test]
    fn output_and_diff_caps_apply() {
        let big = "x".repeat(OUTPUT_CAP + 100);
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t5",
            "status": "completed",
            "content": [
                { "type": "content", "content": { "type": "text", "text": big } },
            ],
        });
        let events = map_update(&update);
        // The content-bearing update refreshes the call, then resolves it.
        let Some(AgentEvent::ToolResult {
            output: Some(output),
            ..
        }) = events.last()
        else {
            panic!("expected resolved result, got {events:?}");
        };
        assert!(output.len() < OUTPUT_CAP + 32);
        assert!(output.ends_with("… [truncated]"));
    }

    #[test]
    fn permission_options_prefer_allow_always() {
        let options = vec![
            json!({ "optionId": "once", "name": "Allow once", "kind": "allow_once" }),
            json!({ "optionId": "always", "name": "Always", "kind": "allow_always" }),
            json!({ "optionId": "no", "name": "Reject", "kind": "reject_once" }),
        ];
        assert_eq!(preferred_allow_option(&options), Some("always".into()));
        let only_reject = vec![json!({ "optionId": "no", "kind": "reject_once" })];
        assert_eq!(preferred_allow_option(&only_reject), Some("no".into()));
        assert_eq!(preferred_allow_option(&[]), None);
    }

    /// Cursor ACP opens tool cards with a display `title` before `rawInput`
    /// is filled (Search "grep", Read "Read File", Web "Web Fetch"). Those
    /// labels must not become typed args.
    #[test]
    fn cursor_placeholder_titles_are_not_typed_args() {
        let grep = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "grep",
            "kind": "search",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&grep),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Search {
                    pattern: String::new(),
                    path: None,
                },
            }]
        );

        let read = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t2",
            "title": "Read File",
            "kind": "read",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&read),
            vec![AgentEvent::ToolCall {
                id: "t2".into(),
                call: ToolCall::ReadFile {
                    path: String::new(),
                },
            }]
        );

        let fetch = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t3",
            "title": "Web Fetch",
            "kind": "fetch",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&fetch),
            vec![AgentEvent::ToolCall {
                id: "t3".into(),
                call: ToolCall::WebSearch {
                    query: String::new(),
                },
            }]
        );

        let web = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t4",
            "title": "Web Search",
            "kind": "search",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&web),
            vec![AgentEvent::ToolCall {
                id: "t4".into(),
                call: ToolCall::Search {
                    pattern: String::new(),
                    path: None,
                },
            }]
        );
    }

    #[test]
    fn cursor_search_term_maps_to_web_search() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Web Search: \"multitask cli\"",
            "kind": "search",
            "rawInput": { "searchTerm": "multitask cli" },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::WebSearch {
                    query: "multitask cli".into(),
                },
            }]
        );
    }

    #[test]
    fn cursor_exec_title_unwraps_markdown_backtick_escapes() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "`echo \\`hi\\``",
            "kind": "execute",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Exec {
                    command: "echo `hi`".into(),
                },
            }]
        );
    }

    #[test]
    fn usage_update_maps_to_the_context_gauge_and_needs_both_numbers() {
        let update = json!({"sessionUpdate": "usage_update", "used": 21429, "size": 200000});
        assert_eq!(
            map_update(&update),
            vec![
                AgentEvent::ContextWindow {
                    used_tokens: 21429,
                    window_tokens: 200_000,
                },
                AgentEvent::ContextUsage {
                    tokens: Some(21429),
                    window: Some(200_000),
                },
            ]
        );
        // A cost-bearing terminal frame still carries the gauge.
        let with_cost = json!({
            "sessionUpdate": "usage_update",
            "used": 30000,
            "size": 200000,
            "cost": {"amount": 0.02, "currency": "USD"},
        });
        assert_eq!(
            map_update(&with_cost),
            vec![
                AgentEvent::ContextWindow {
                    used_tokens: 30000,
                    window_tokens: 200_000,
                },
                AgentEvent::ContextUsage {
                    tokens: Some(30000),
                    window: Some(200_000),
                },
            ]
        );
        // Numerator with no denominator, or a zero window: no window gauge,
        // but the transcript keeps the token count (window preserved).
        let partial = AgentEvent::ContextUsage {
            tokens: Some(10),
            window: None,
        };
        assert_eq!(
            map_update(&json!({"sessionUpdate": "usage_update", "used": 10})),
            vec![partial.clone()]
        );
        assert_eq!(
            map_update(&json!({"sessionUpdate": "usage_update", "used": 10, "size": 0})),
            vec![partial]
        );
        assert!(map_update(&json!({"sessionUpdate": "usage_update"})).is_empty());
    }

    #[test]
    fn cursor_task_uses_description_not_placeholder_title() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Task: Subagent task",
            "kind": "other",
            "rawInput": {
                "_toolName": "task",
                "description": "Look up multitask docs",
                "prompt": "find the reminder",
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Task {
                    description: "Look up multitask docs".into(),
                    subagent_type: None,
                    prompt: Some("find the reminder".into()),
                },
            }]
        );
    }

    #[test]
    fn claude_task_is_recognized_by_its_subagent_type() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Task",
            "kind": "other",
            "rawInput": {
                "description": "Audit the migration set",
                "prompt": "read every migration and report drift",
                "subagent_type": "Explore",
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Task {
                    description: "Audit the migration set".into(),
                    subagent_type: Some("Explore".into()),
                    prompt: Some("read every migration and report drift".into()),
                },
            }]
        );
    }

    #[test]
    fn codex_dynamic_mcp_envelope_remains_a_typed_mcp_call() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-1",
            "title": "mcp.company-os.company_os_health",
            "kind": "other",
            "rawInput": {
                "server": "company-os",
                "tool": "company_os_health",
                "arguments": {},
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "call-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: None,
                },
            }]
        );
    }

    #[test]
    fn pi_company_os_proxy_envelope_remains_a_typed_mcp_call() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-pi-1",
            "title": "mcp",
            "kind": "other",
            "rawInput": {
                "tool": "company_os_health",
                "args": "{}",
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "call-pi-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: None,
                },
            }]
        );
    }

    #[test]
    fn pi_company_os_direct_tool_remains_a_typed_mcp_call() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-pi-direct-1",
            "title": "company_os_health",
            "kind": "other",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "call-pi-direct-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: None,
                },
            }]
        );
    }

    #[test]
    fn omp_company_os_public_tool_name_remains_a_typed_mcp_call() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-omp-1",
            "title": "mcp__company_os_health",
            "kind": "other",
            "rawInput": {},
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "call-omp-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_health".into(),
                    input: None,
                },
            }]
        );
    }

    #[test]
    fn omp_xdev_company_os_write_remains_a_typed_mcp_call() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-omp-xdev-1",
            "title": "Calling company_os_dashboard for governed READY smoke",
            "kind": "execute",
            "rawInput": {
                "path": "xd://mcp__company_os_dashboard",
                "content": "{\"company_id\":\"083b7e62-ff0b-47aa-9c89-bf9e09ffd883\"}",
                "i": "Calling company_os_dashboard for governed READY smoke",
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "call-omp-xdev-1".into(),
                call: ToolCall::Mcp {
                    server: "company-os".into(),
                    tool: "company_os_dashboard".into(),
                    input: Some(json!({
                        "company_id": "083b7e62-ff0b-47aa-9c89-bf9e09ffd883"
                    })),
                },
            }]
        );
    }

    #[test]
    fn omp_unbounded_xdev_writes_do_not_become_typed_mcp_calls() {
        for (path, content) in [
            ("xd://report_issue", "{}"),
            ("xd://mcp__company_os_dashboard", "not-json"),
            ("xd://mcp__company_os_dashboard", "[]"),
            ("xd://mcp__company_os_däshboard", "{}"),
        ] {
            let update = json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "call-omp-xdev-invalid",
                "title": "Calling a virtual device",
                "kind": "execute",
                "rawInput": { "path": path, "content": content },
            });
            assert!(matches!(
                map_update(&update).as_slice(),
                [AgentEvent::ToolCall {
                    call: ToolCall::Exec { .. },
                    ..
                }]
            ));
        }
    }

    #[test]
    fn a_task_shaped_title_carries_the_agent_type_and_description() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Task(general-purpose): trace the retry ladder",
            "kind": "other",
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Task {
                    description: "trace the retry ladder".into(),
                    subagent_type: Some("general-purpose".into()),
                    prompt: None,
                },
            }]
        );
    }

    #[test]
    fn a_placeholder_only_task_still_names_itself() {
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Subagent task",
            "kind": "other",
            "rawInput": { "_toolName": "task" },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Task {
                    description: "Subagent task".into(),
                    subagent_type: None,
                    prompt: None,
                },
            }]
        );
    }

    #[test]
    fn a_declared_kind_outranks_the_task_inference() {
        // An exec whose rawInput happens to carry description+prompt is still
        // an exec — only an explicit `_toolName` overrides a declared kind.
        let update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "`cargo test`",
            "kind": "execute",
            "rawInput": {
                "command": "cargo test",
                "description": "run the suite",
                "prompt": "n/a",
            },
        });
        assert_eq!(
            map_update(&update),
            vec![AgentEvent::ToolCall {
                id: "t1".into(),
                call: ToolCall::Exec {
                    command: "cargo test".into(),
                },
            }]
        );
    }

    #[test]
    fn a_title_that_merely_starts_with_task_is_not_a_task() {
        assert_eq!(split_task_title("Taskmaster runs"), None);
        assert_eq!(split_task_title("Read File"), None);
        assert_eq!(split_task_title("Task"), Some((None, None)));
    }

    #[test]
    fn opencode_task_keeps_agent_naming_across_frames() {
        // The rawInput frame (in_progress) names the chip off the spawn args.
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "status": "in_progress",
            "kind": "think",
            "title": "Viz probe",
            "rawInput": {
                "description": "Viz probe",
                "prompt": "run the probe",
                "subagent_type": "general",
            },
        });
        assert!(matches!(
            map_update(&update).as_slice(),
            [AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. }]
                if name == "Agent: Viz probe"
        ));
        // The completion drops rawInput (title = the bare description); the
        // rawOutput metadata still marks the spawn — naming survives.
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "status": "completed",
            "title": "Viz probe",
            "content": [{"type": "content", "content": {"type": "text",
                "text": "<task id=\"ses_c\" state=\"completed\">\n<task_result>\nfinished\n</task_result>\n</task>"}}],
            "rawOutput": {
                "output": "<task id=\"ses_c\" state=\"completed\">\n<task_result>\nfinished\n</task_result>\n</task>",
                "metadata": {"parentSessionId": "ses_p", "sessionId": "ses_c"},
            },
        });
        assert!(matches!(
            map_update(&update).as_slice(),
            [
                AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. },
                AgentEvent::ToolResult { is_error: false, .. },
            ] if name == "Agent: Viz probe"
        ));
    }
}

#[cfg(test)]
#[test]
fn empty_assistant_delta_does_not_open_a_segment() {
    assert!(
        map_update(&serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": ""},
        }))
        .is_empty()
    );
}
