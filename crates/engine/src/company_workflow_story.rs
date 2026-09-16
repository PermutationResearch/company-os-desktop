//! Reduction from Company OS' server-owned run story into the native desktop
//! workflow interface. Raw prompts, payloads, tool inputs, and credentials are
//! intentionally not represented by the target types.

use std::collections::{HashMap, HashSet};

use company_os_viewport::{
    COMPANY_WORKFLOW_DASHBOARD_SCHEMA, CompanyWorkflowDashboardProjection,
    CompanyWorkflowStoryProjection, WorkflowBranchProjection, WorkflowControllerProjection,
    WorkflowDecisionBlockProjection, WorkflowDecisionChoiceProjection, WorkflowDecisionProjection,
    WorkflowDecisionReceiptProjection, WorkflowEconomicsProjection, WorkflowEventProjection,
    WorkflowEvidenceRef, WorkflowFrameProjection, WorkflowInspectorItemProjection,
    WorkflowLegalActionProjection, WorkflowNodeProjection, WorkflowRunProjection,
    WorkflowTrustAxisProjection, WorkflowTrustVerdictProjection, WorkflowWaitProjection,
    provider_display_name, sanitize_public_text,
};
use serde_json::Value;

pub(crate) fn project_dashboard(
    company_id: &str,
    runs_value: &Value,
    story_value: Option<&Value>,
    selected_run_id: Option<&str>,
) -> Result<CompanyWorkflowDashboardProjection, String> {
    let mut runs: Vec<WorkflowRunProjection> = rows(runs_value, "runs")
        .iter()
        .filter_map(project_run)
        .collect();
    let selected_id = selected_run_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| runs.first().map(|run| run.run_id.as_str()));
    let selected_story = match (selected_id, story_value) {
        (Some(selected_id), Some(story_value)) => {
            let run = runs
                .iter()
                .find(|run| run.run_id == selected_id)
                .cloned()
                .ok_or_else(|| {
                    "selected workflow run is outside the bounded run catalog".to_owned()
                })?;
            Some(project_story(company_id, run, story_value)?)
        }
        _ => None,
    };
    if let Some(story) = selected_story.as_ref()
        && let Some(run) = runs.iter_mut().find(|run| run.run_id == story.run.run_id)
    {
        *run = story.run.clone();
    }
    let revision = selected_story
        .as_ref()
        .map(|story| story.revision)
        .unwrap_or(0);
    Ok(CompanyWorkflowDashboardProjection {
        schema: COMPANY_WORKFLOW_DASHBOARD_SCHEMA.to_owned(),
        company_id: company_id.to_owned(),
        revision,
        base_revision: None,
        stale: false,
        runs,
        selected_story,
    })
}

fn project_run(value: &Value) -> Option<WorkflowRunProjection> {
    let run_id = field(value, &["id", "run_id"])?;
    let external_system = field(value, &["external_system"]).unwrap_or_else(|| "company-os".into());
    let meta = value.get("meta").unwrap_or(&Value::Null);
    let backend = field(meta, &["execution_backend"])
        .or_else(|| {
            meta.get("execution_envelope_evidence")
                .and_then(|envelope| field(envelope, &["execution_backend"]))
        })
        .unwrap_or_else(|| external_system.clone());
    let model = field(meta, &["model", "provider_model", "default_model"]);
    let status = field(value, &["status"]).unwrap_or_else(|| "unknown".into());
    let terminal = terminal_status(&status);
    let summary = field(value, &["summary"]);
    let title = summary
        .clone()
        .filter(|summary| !summary.is_empty())
        .unwrap_or_else(|| {
            format!(
                "{} workflow",
                provider_display_name(&backend, &external_system)
            )
        });
    Some(WorkflowRunProjection {
        run_id,
        task_id: field(value, &["task_id"]),
        company_agent_id: field(value, &["company_agent_id"]),
        title,
        status: sanitize_public_text(&status),
        terminal,
        provider: provider_display_name(&backend, &external_system),
        backend: sanitize_public_text(&backend),
        model,
        external_system: sanitize_public_text(&external_system),
        summary,
        started_at: field(value, &["started_at"]).unwrap_or_default(),
        finished_at: field(value, &["finished_at"]),
        needs_human: bool_field(meta, &["needs_human"])
            || matches!(status.as_str(), "waiting" | "error" | "cancelled"),
    })
}

fn project_story(
    company_id: &str,
    mut run: WorkflowRunProjection,
    story: &Value,
) -> Result<CompanyWorkflowStoryProjection, String> {
    if field(story, &["schema"]).as_deref() != Some("hsm.company_os.run_story.v1") {
        return Err("Company OS run story uses an unsupported schema".to_owned());
    }
    let story_run = story.get("run").unwrap_or(&Value::Null);
    let story_run_id = field(story_run, &["id"]).unwrap_or_default();
    if story_run_id != run.run_id {
        return Err("Company OS run story does not match the selected run".to_owned());
    }
    run.status = field(story_run, &["status"]).unwrap_or(run.status);
    run.terminal = bool_field(story_run, &["terminal"]);
    run.summary = field(story_run, &["summary"]).or(run.summary);
    run.finished_at = field(story_run, &["finished_at"]).or(run.finished_at);
    run.external_system = field(story_run, &["external_system"]).unwrap_or(run.external_system);
    if let Some(task) = story_run.get("task") {
        run.title = field(task, &["title"]).unwrap_or(run.title);
        run.needs_human |= bool_field(task, &["requires_human"]);
    }

    let events: Vec<WorkflowEventProjection> = rows(story, "events")
        .iter()
        .filter_map(project_event)
        .collect();
    if run.model.is_none() {
        run.model = events.iter().rev().find_map(|event| event.model.clone());
    }
    if run.backend.is_empty() || run.backend == run.external_system {
        if let Some(backend) = events.iter().rev().find_map(|event| event.backend.clone()) {
            run.backend = backend;
        }
    }
    run.provider = provider_display_name(&run.backend, &run.external_system);

    let raw_frames = rows(story, "frames");
    let frames: Vec<WorkflowFrameProjection> =
        raw_frames.iter().filter_map(project_frame).collect();
    let frame_parents: HashMap<String, Option<String>> = frames
        .iter()
        .map(|frame| (frame.frame_id.clone(), frame.parent_frame_id.clone()))
        .collect();
    let frame_by_id: HashMap<&str, &WorkflowFrameProjection> = frames
        .iter()
        .map(|frame| (frame.frame_id.as_str(), frame))
        .collect();
    let nodes: Vec<WorkflowNodeProjection> = rows(story, "node_tree")
        .iter()
        .filter_map(|value| project_node(value, &frame_by_id, &frame_parents))
        .collect();
    let legal_actions: Vec<WorkflowLegalActionProjection> = rows(story, "legal_actions")
        .iter()
        .filter_map(project_legal_action)
        .collect();
    let approval_actions: HashSet<String> = legal_actions
        .iter()
        .filter(|action| action.action_id == "decide_approval")
        .flat_map(|action| action.evidence_refs.iter())
        .filter(|reference| reference.kind == "approval_request")
        .map(|reference| reference.id.clone())
        .collect();
    let decisions: Vec<WorkflowDecisionProjection> = raw_frames
        .iter()
        .filter_map(|frame| project_decision(frame, &approval_actions))
        .collect();
    run.needs_human |= decisions
        .iter()
        .any(|decision| decision.status == "pending");

    let projection = story.get("projection").unwrap_or(&Value::Null);
    let next_action = story_run.get("next_action").unwrap_or(&Value::Null);
    let blocker = story_run.get("current_blocker").unwrap_or(&Value::Null);
    let economics = project_economics(story.get("economics").unwrap_or(&Value::Null));
    let trust = project_trust(story.get("trust"));
    let replay_max_event_seq = events
        .iter()
        .map(|event| event.event_seq)
        .max()
        .unwrap_or(0);
    let revision = int_field(story, &["revision"])
        .or_else(|| int_field(story_run, &["revision"]))
        .unwrap_or(replay_max_event_seq);
    let branches = project_branches(story.get("receipts").unwrap_or(&Value::Null));
    let trace = events.iter().map(project_trace_item).collect();
    let conversation = events
        .iter()
        .filter(|event| {
            let kind = event.event_type.to_ascii_lowercase();
            kind.contains("message") || kind.contains("conversation") || kind.contains("chat")
        })
        .map(project_conversation_item)
        .collect();
    let receipt_items = project_receipt_items(story.get("receipts").unwrap_or(&Value::Null));
    Ok(CompanyWorkflowStoryProjection {
        schema: "company_os.desktop_workflow_story.v1".to_owned(),
        company_id: company_id.to_owned(),
        run,
        revision,
        degraded: bool_field(projection, &["degraded"]),
        degraded_reasons: strings(projection.get("reasons")),
        result_withheld: bool_field(projection, &["result_withheld"]),
        trust,
        nodes,
        frames,
        events,
        branches,
        trace,
        conversation,
        receipts: receipt_items,
        controller: WorkflowControllerProjection {
            status: field(story_run, &["status"]).unwrap_or_else(|| "unknown".into()),
            outcome: field(story_run, &["outcome"]).unwrap_or_else(|| "active".into()),
            terminal: bool_field(story_run, &["terminal"]),
            blocker: field(blocker, &["label"]),
            next_action: field(next_action, &["label"]).unwrap_or_else(|| "Observe run".into()),
            legal_actions,
        },
        decisions,
        economics,
        replay_max_event_seq,
    })
}

fn project_trust(value: Option<&Value>) -> WorkflowTrustVerdictProjection {
    let Some(value) = value.filter(|value| {
        field(value, &["schema"]).as_deref() == Some("hsm.company_os.trust_verdict.v1")
    }) else {
        return WorkflowTrustVerdictProjection::default();
    };
    WorkflowTrustVerdictProjection {
        schema: "hsm.company_os.trust_verdict.v1".to_owned(),
        execution_integrity: project_trust_axis(
            value.get("execution_integrity"),
            &["pass", "fail", "unknown"],
            "unknown",
            "Execution integrity has not been proven",
        ),
        outcome_quality: project_trust_axis(
            value.get("outcome_quality"),
            &["pass", "fail", "needs_review", "not_evaluated"],
            "not_evaluated",
            "Result quality has not been independently evaluated",
        ),
        recommendation: field(value, &["recommendation"])
            .unwrap_or_else(|| "Inspect both trust axes before relying on this result.".to_owned()),
    }
}

fn project_trust_axis(
    value: Option<&Value>,
    allowed_states: &[&str],
    fallback_state: &str,
    fallback_label: &str,
) -> WorkflowTrustAxisProjection {
    let value = value.unwrap_or(&Value::Null);
    let state = field(value, &["state"])
        .filter(|state| allowed_states.contains(&state.as_str()))
        .unwrap_or_else(|| fallback_state.to_owned());
    let reason_codes = strings(value.get("reason_codes"));
    WorkflowTrustAxisProjection {
        state,
        label: field(value, &["label"]).unwrap_or_else(|| fallback_label.to_owned()),
        reason_codes: if reason_codes.is_empty() {
            vec!["trust_projection_missing".to_owned()]
        } else {
            reason_codes
        },
        evidence_refs: refs(value.get("evidence_refs")),
    }
}

fn project_node(
    value: &Value,
    frame_by_id: &HashMap<&str, &WorkflowFrameProjection>,
    frame_parents: &HashMap<String, Option<String>>,
) -> Option<WorkflowNodeProjection> {
    let latest_frame_id = field(value, &["latest_frame_id"])?;
    let frame = frame_by_id.get(latest_frame_id.as_str()).copied();
    Some(WorkflowNodeProjection {
        node_key: field(value, &["node_key"]).unwrap_or_else(|| latest_frame_id.clone()),
        node_id: field(value, &["node_id"]).unwrap_or_else(|| "node".into()),
        node_kind: field(value, &["node_kind"]).unwrap_or_else(|| "task".into()),
        node_order: int_field(value, &["node_order"]).unwrap_or_default(),
        depth: frame_depth(&latest_frame_id, frame_parents),
        status: field(value, &["status"]).unwrap_or_else(|| "pending".into()),
        latest_frame_id,
        frame_ids: strings(value.get("frame_ids")),
        iteration_index: int_field(value, &["iteration_index"]),
        composition_child_index: int_field(value, &["composition_child_index"]),
        start_event_seq: frame.and_then(|frame| frame.start_event_seq),
        end_event_seq: frame.and_then(|frame| frame.end_event_seq),
    })
}

fn frame_depth(frame_id: &str, parents: &HashMap<String, Option<String>>) -> usize {
    let mut depth = 0usize;
    let mut current = parents.get(frame_id).and_then(Clone::clone);
    let mut seen = HashSet::new();
    while let Some(parent) = current {
        if depth >= 16 || !seen.insert(parent.clone()) {
            break;
        }
        depth += 1;
        current = parents.get(&parent).and_then(Clone::clone);
    }
    depth
}

fn project_frame(value: &Value) -> Option<WorkflowFrameProjection> {
    Some(WorkflowFrameProjection {
        frame_id: field(value, &["id"])?,
        node_id: field(value, &["node_id"]).unwrap_or_else(|| "node".into()),
        node_kind: field(value, &["node_kind"]).unwrap_or_else(|| "task".into()),
        attempt: int_field(value, &["attempt"]).unwrap_or(1),
        status: field(value, &["status"]).unwrap_or_else(|| "pending".into()),
        parent_frame_id: field(value, &["parent_frame_id"]),
        iteration_index: int_field(value, &["iteration_index"]),
        start_event_seq: int_field(value, &["start_event_seq"]),
        end_event_seq: int_field(value, &["end_event_seq"]),
        producer_actor: field(value, &["producer_actor"]),
        reviewer_actor: field(value, &["reviewer_actor"]),
        started_at: field(value, &["started_at"]),
        finished_at: field(value, &["finished_at"]),
        output_refs: refs(value.get("output_refs")),
        evidence_refs: refs(value.get("evidence_refs")),
        wait: value.get("wait").and_then(project_wait),
    })
}

fn project_wait(value: &Value) -> Option<WorkflowWaitProjection> {
    Some(WorkflowWaitProjection {
        predicate: field(value, &["predicate"])?,
        next_evaluation_at: field(value, &["next_evaluation_at"]),
        deadline_at: field(value, &["deadline_at"]),
        evaluation_count: int_field(value, &["evaluation_count"]).unwrap_or_default(),
    })
}

fn project_event(value: &Value) -> Option<WorkflowEventProjection> {
    Some(WorkflowEventProjection {
        event_id: field(value, &["id"])?,
        event_seq: int_field(value, &["event_seq"])?,
        event_type: field(value, &["event_type"]).unwrap_or_else(|| "event".into()),
        phase: field(value, &["phase"]).unwrap_or_else(|| "runtime".into()),
        timestamp: field(value, &["ts"]).unwrap_or_default(),
        lane: field(value, &["lane"]),
        backend: field(value, &["backend"]),
        model: field(value, &["model"]),
        tool_name: field(value, &["tool_name"]),
        duration_ms: int_field(value, &["duration_ms"]),
        error_code: field(value, &["error_code"]),
        workflow_frame_id: field(value, &["workflow_frame_id"]),
        workflow_node_id: field(value, &["workflow_node_id"]),
    })
}

fn project_legal_action(value: &Value) -> Option<WorkflowLegalActionProjection> {
    Some(WorkflowLegalActionProjection {
        action_id: field(value, &["id"])?,
        label: field(value, &["label"]).unwrap_or_else(|| "Action".into()),
        method: field(value, &["method"]),
        endpoint: field(value, &["endpoint"]),
        requires_authorization: bool_field(value, &["requires_authorization"]),
        evidence_refs: refs(value.get("evidence_refs")),
    })
}

fn project_decision(
    value: &Value,
    allowed: &HashSet<String>,
) -> Option<WorkflowDecisionProjection> {
    let approval = value.get("approval")?;
    let approval_id = field(approval, &["id"])?;
    let envelope = approval
        .get("decision_envelope")
        .or_else(|| approval.get("decisionEnvelope"))
        .unwrap_or(&Value::Null);
    let digests = envelope.get("digests").unwrap_or(&Value::Null);
    let allowed_channels = strings(
        envelope
            .get("allowed_channels")
            .or_else(|| envelope.get("allowedChannels")),
    );
    let choices: Vec<WorkflowDecisionChoiceProjection> = rows(envelope, "choices")
        .iter()
        .filter_map(project_decision_choice)
        .filter(|choice| matches!(choice.id.as_str(), "approved" | "rejected"))
        .collect();
    let desktop_channel_allowed = allowed_channels
        .iter()
        .any(|channel| channel == "company_os_desktop");
    let status = field(approval, &["status"]).unwrap_or_else(|| "pending".into());
    Some(WorkflowDecisionProjection {
        approval_id: approval_id.clone(),
        frame_id: field(value, &["id"])?,
        node_id: field(value, &["node_id"]).unwrap_or_else(|| "approval".into()),
        status: status.clone(),
        risk_domain: field(approval, &["risk_domain"]).unwrap_or_else(|| "workflow".into()),
        risk_level: field(approval, &["risk_level"]).unwrap_or_else(|| "unknown".into()),
        action_type: field(approval, &["action_type"]).unwrap_or_else(|| "workflow".into()),
        policy_reason: field(approval, &["policy_reason"])
            .unwrap_or_else(|| "Company OS policy requires an authorized human decision.".into()),
        requested_by: field(approval, &["requested_by"]),
        decided_by: field(approval, &["decided_by"]),
        expires_at: field(approval, &["expires_at"]),
        can_decide: status == "pending"
            && allowed.contains(&approval_id)
            && desktop_channel_allowed
            && !choices.is_empty(),
        presentation_revision: int_field(
            envelope,
            &["presentation_revision", "presentationRevision"],
        )
        .unwrap_or_default(),
        subject_digest: field(digests, &["subject", "subject_digest"]).unwrap_or_default(),
        presentation_digest: field(digests, &["presentation", "presentation_digest"])
            .unwrap_or_default(),
        request_digest: field(digests, &["request", "request_digest"]).unwrap_or_default(),
        audience: strings(envelope.get("audience")),
        allowed_channels,
        presentation: rows(envelope, "presentation")
            .iter()
            .filter_map(project_decision_block)
            .collect(),
        choices,
        receipt: approval
            .get("decision_receipt")
            .or_else(|| approval.get("decisionReceipt"))
            .and_then(project_decision_receipt),
    })
}

fn project_decision_block(value: &Value) -> Option<WorkflowDecisionBlockProjection> {
    Some(WorkflowDecisionBlockProjection {
        kind: field(value, &["kind"]).unwrap_or_else(|| "text".into()),
        label: field(value, &["label"]).unwrap_or_default(),
        text: field(value, &["text", "value"])?,
    })
}

fn project_decision_choice(value: &Value) -> Option<WorkflowDecisionChoiceProjection> {
    Some(WorkflowDecisionChoiceProjection {
        id: field(value, &["id"])?,
        label: field(value, &["label"])?,
        effect: field(value, &["effect"]).unwrap_or_default(),
    })
}

fn project_decision_receipt(value: &Value) -> Option<WorkflowDecisionReceiptProjection> {
    let schema = field(value, &["schema"])?;
    if schema != "hsm.company_os.workflow_decision_receipt.v1" {
        return None;
    }
    Some(WorkflowDecisionReceiptProjection {
        schema,
        event_id: field(value, &["event_id", "eventId"])?,
        event_seq: int_field(value, &["event_seq", "eventSeq"])?,
        decision: field(value, &["decision"])?,
        decided_by: field(value, &["decided_by", "decidedBy"])?,
        decided_at: field(value, &["decided_at", "decidedAt"])?,
        source_channel: field(value, &["source_channel", "sourceChannel"])?,
        idempotency_key: field(value, &["idempotency_key", "idempotencyKey"])?,
    })
}

fn project_branches(receipts: &Value) -> Vec<WorkflowBranchProjection> {
    let mut projected = Vec::new();
    for fork in rows(receipts, "forks") {
        let winner = field(fork, &["winner_branch_id"]);
        let fork_seq = int_field(fork, &["fork_point_sequence"]);
        for (index, branch) in rows(fork, "branches").iter().enumerate() {
            let Some(branch_id) = field(branch, &["id"]) else {
                continue;
            };
            projected.push(WorkflowBranchProjection {
                label: field(branch, &["label"]).unwrap_or_else(|| format!("Branch {}", index + 1)),
                state: field(branch, &["state"]).unwrap_or_else(|| "unknown".into()),
                branch_run_id: field(branch, &["branch_run_id"]),
                source_frame_id: field(branch, &["source_frame_id"]),
                fork_point_event_seq: fork_seq,
                winner: winner.as_deref() == Some(branch_id.as_str()),
                lane: index + 1,
                branch_id,
            });
        }
    }
    projected
}

fn project_trace_item(event: &WorkflowEventProjection) -> WorkflowInspectorItemProjection {
    let mut detail = vec![event.phase.clone()];
    if let Some(lane) = event.lane.clone() {
        detail.push(lane);
    }
    if let Some(tool) = event.tool_name.clone() {
        detail.push(format!("tool {tool}"));
    }
    if let Some(error) = event.error_code.clone() {
        detail.push(format!("error {error}"));
    }
    WorkflowInspectorItemProjection {
        item_id: event.event_id.clone(),
        kind: "trace".into(),
        title: format!("#{} {}", event.event_seq, event.event_type),
        summary: detail.join(" · "),
        event_seq: Some(event.event_seq),
        timestamp: Some(event.timestamp.clone()),
        digest: None,
    }
}

fn project_conversation_item(event: &WorkflowEventProjection) -> WorkflowInspectorItemProjection {
    let speaker = if event.event_type.to_ascii_lowercase().contains("assistant") {
        "Assistant"
    } else if event.event_type.to_ascii_lowercase().contains("user") {
        "Operator"
    } else {
        "Conversation"
    };
    WorkflowInspectorItemProjection {
        item_id: event.event_id.clone(),
        kind: "conversation".into(),
        title: format!("{speaker} event"),
        summary: format!(
            "{} · content remains in Company OS evidence",
            event.event_type
        ),
        event_seq: Some(event.event_seq),
        timestamp: Some(event.timestamp.clone()),
        digest: None,
    }
}

fn project_receipt_items(receipts: &Value) -> Vec<WorkflowInspectorItemProjection> {
    const SECTIONS: [(&str, &str); 6] = [
        ("snapshots", "Snapshot"),
        ("rewind_points", "Rewind point"),
        ("forks", "Fork"),
        ("subagents", "Subagent"),
        ("artifacts", "Artifact"),
        ("bead_correlations", "Bead correlation"),
    ];
    let mut items = Vec::new();
    for (section, label) in SECTIONS {
        for (index, value) in rows(receipts, section).iter().enumerate() {
            let id = field(value, &["id", "snapshot_id", "child_run_id"])
                .unwrap_or_else(|| format!("{section}-{index}"));
            let digest = field(
                value,
                &["hash", "content_digest", "definition_hash", "receipt_id"],
            );
            let timestamp = field(value, &["created_at", "selected_at", "settled_at"]);
            let event_seq = int_field(value, &["event_seq", "fork_point_sequence"]);
            let state = field(value, &["status", "state", "outcome", "phase"])
                .unwrap_or_else(|| "recorded".into());
            items.push(WorkflowInspectorItemProjection {
                item_id: id,
                kind: section.into(),
                title: label.into(),
                summary: state,
                event_seq,
                timestamp,
                digest,
            });
        }
    }
    items
}

fn project_economics(value: &Value) -> WorkflowEconomicsProjection {
    let usage = value.get("usage").unwrap_or(&Value::Null);
    WorkflowEconomicsProjection {
        known: bool_field(usage, &["known"]),
        prompt_tokens: int_field(usage, &["prompt_tokens"]).unwrap_or_default(),
        completion_tokens: int_field(usage, &["completion_tokens"]).unwrap_or_default(),
        total_tokens: int_field(usage, &["total_tokens"]).unwrap_or_default(),
        cost_usd: usage.get("cost_usd").and_then(Value::as_f64),
        providers: strings(usage.get("providers")),
        models: strings(usage.get("models")),
    }
}

fn terminal_status(status: &str) -> bool {
    matches!(status, "success" | "error" | "cancelled")
}

fn rows<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn field(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(sanitize_public_text)
        .filter(|value| !value.is_empty())
}

fn bool_field(value: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_bool))
        .unwrap_or(false)
}

fn int_field(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_i64))
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(sanitize_public_text)
        .filter(|value| !value.is_empty())
        .take(256)
        .collect()
}

fn refs(value: Option<&Value>) -> Vec<WorkflowEvidenceRef> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reference| {
            if let Some(id) = reference.as_str() {
                return Some(WorkflowEvidenceRef {
                    kind: "artifact".into(),
                    id: sanitize_public_text(id),
                    event_seq: None,
                });
            }
            Some(WorkflowEvidenceRef {
                kind: field(reference, &["kind"])?,
                id: field(reference, &["id"])?,
                event_seq: int_field(reference, &["event_seq"]),
            })
        })
        .take(512)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dashboard_reduces_provider_graph_replay_controller_and_decision() {
        let run_id = "11111111-1111-1111-1111-111111111111";
        let frame_id = "22222222-2222-2222-2222-222222222222";
        let approval_id = "33333333-3333-3333-3333-333333333333";
        let runs = json!({"runs":[{
            "id":run_id,"task_id":"44444444-4444-4444-4444-444444444444",
            "external_system":"company-os","status":"waiting","started_at":"2026-08-20T10:00:00Z",
            "meta":{"execution_backend":"vendor_cli:claude_code","needs_human":true}
        }]});
        let story = json!({
            "schema":"hsm.company_os.run_story.v1",
            "revision":3,
            "projection":{"degraded":false,"reasons":[],"result_withheld":false},
            "run":{"id":run_id,"status":"waiting","terminal":false,"outcome":"operator_handoff",
                "external_system":"company-os","task":{"title":"Ship reviewed change","requires_human":true},
                "next_action":{"label":"Decide approval"},
                "current_blocker":{"label":"A workflow approval decision is required"}},
            "trust":{"schema":"hsm.company_os.trust_verdict.v1",
                "execution_integrity":{"state":"unknown","label":"Settlement pending",
                    "reason_codes":["settlement_pending"],"evidence_refs":[]},
                "outcome_quality":{"state":"fail","label":"Independent evaluation failed",
                    "reason_codes":["quality_evaluation_failed"],
                    "evidence_refs":[{"kind":"outcome_quality_verdict","id":"quality-1"}]},
                "recommendation":"Do not rely on the result."},
            "node_tree":[{"node_key":"ship","node_id":"ship","node_kind":"approval","node_order":0,
                "status":"waiting","latest_frame_id":frame_id,"frame_ids":[frame_id]}],
            "frames":[{"id":frame_id,"node_id":"ship","node_kind":"approval","attempt":1,"status":"waiting",
                "start_event_seq":2,"evidence_refs":[{"kind":"workflow_frame","id":frame_id}],
                "approval":{"id":approval_id,"status":"pending","risk_domain":"release","risk_level":"high",
                    "action_type":"ship","policy_reason":"DRI review required","requested_by":"builder",
                    "decision_envelope":{"presentation_revision":1,"audience":["authorized_human"],
                        "allowed_channels":["company_os_desktop"],
                        "presentation":[{"kind":"headline","label":"Decision","text":"Approve ship?"}],
                        "choices":[{"id":"approved","label":"Approve","effect":"Continue"}],
                        "digests":{"subject":"subject-digest","presentation":"presentation-digest","request":"request-digest"}}}}],
            "events":[{"id":"event-1","event_seq":2,"event_type":"workflow_frame_waiting","phase":"approval",
                "ts":"2026-08-20T10:01:00Z","backend":"vendor_cli:claude_code","model":"claude-sonnet-4"},
                {"id":"event-2","event_seq":3,"event_type":"assistant_message","phase":"runtime",
                "ts":"2026-08-20T10:01:01Z"}],
            "receipts":{"forks":[{"id":"fork-1","fork_point_sequence":2,"winner_branch_id":"branch-a",
                "branches":[{"id":"branch-a","label":"Safe path","state":"selected","branch_run_id":"run-branch",
                    "source_frame_id":frame_id}]}]},
            "economics":{"usage":{"known":true,"prompt_tokens":12,"completion_tokens":8,"total_tokens":20,
                "cost_usd":0.01,"providers":["anthropic"],"models":["claude-sonnet-4"]}},
            "legal_actions":[{"id":"decide_approval","label":"Decide approval","method":"POST",
                "endpoint":"/api/company/companies/x/workflow-approvals/y/decision","requires_authorization":true,
                "evidence_refs":[{"kind":"approval_request","id":approval_id}]}]
        });

        let dashboard = project_dashboard("company-1", &runs, Some(&story), Some(run_id)).unwrap();
        assert_eq!(dashboard.revision, 3);
        let selected = dashboard.selected_story.unwrap();
        assert_eq!(selected.run.provider, "Claude Code");
        assert_eq!(selected.run.model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(selected.nodes[0].start_event_seq, Some(2));
        assert_eq!(selected.controller.next_action, "Decide approval");
        assert!(selected.decisions[0].can_decide);
        assert_eq!(selected.decisions[0].request_digest, "request-digest");
        assert_eq!(selected.decisions[0].presentation.len(), 1);
        assert_eq!(selected.economics.total_tokens, 20);
        assert_eq!(selected.events[0].event_seq, 2);
        assert_eq!(selected.revision, 3);
        assert_eq!(selected.branches.len(), 1);
        assert!(selected.branches[0].winner);
        assert_eq!(selected.trace.len(), 2);
        assert_eq!(selected.conversation.len(), 1);
        assert_eq!(selected.trust.execution_integrity.state, "unknown");
        assert_eq!(selected.trust.outcome_quality.state, "fail");
        assert_eq!(selected.trust.outcome_quality.evidence_refs.len(), 1);
        assert_eq!(selected.trust.recommendation, "Do not rely on the result.");
    }

    #[test]
    fn dashboard_refuses_a_story_for_a_different_run() {
        let runs = json!({"runs":[{"id":"run-a","external_system":"pi","status":"running","started_at":"now"}]});
        let story = json!({"schema":"hsm.company_os.run_story.v1","run":{"id":"run-b"}});
        assert!(project_dashboard("company", &runs, Some(&story), Some("run-a")).is_err());
    }

    #[test]
    fn missing_or_invalid_trust_never_defaults_to_pass() {
        let runs = json!({"runs":[{"id":"run-a","external_system":"pi","status":"success","started_at":"now"}]});
        let missing = json!({"schema":"hsm.company_os.run_story.v1","run":{"id":"run-a"}});
        let dashboard = project_dashboard("company", &runs, Some(&missing), Some("run-a")).unwrap();
        let trust = dashboard.selected_story.unwrap().trust;
        assert_eq!(trust.execution_integrity.state, "unknown");
        assert_eq!(trust.outcome_quality.state, "not_evaluated");

        let invalid = json!({
            "schema":"hsm.company_os.run_story.v1",
            "run":{"id":"run-a"},
            "trust":{"schema":"hsm.company_os.trust_verdict.v1",
                "execution_integrity":{"state":"excellent"},
                "outcome_quality":{"state":"green"}}
        });
        let dashboard = project_dashboard("company", &runs, Some(&invalid), Some("run-a")).unwrap();
        let trust = dashboard.selected_story.unwrap().trust;
        assert_eq!(trust.execution_integrity.state, "unknown");
        assert_eq!(trust.outcome_quality.state, "not_evaluated");
    }

    #[test]
    fn desktop_decision_authority_requires_server_authored_choices_and_channel() {
        let approval_id = "33333333-3333-3333-3333-333333333333";
        let allowed = HashSet::from([approval_id.to_owned()]);
        let frame = |envelope: Value| {
            json!({
                "id":"22222222-2222-2222-2222-222222222222",
                "node_id":"ship",
                "approval":{
                    "id":approval_id,
                    "status":"pending",
                    "decision_envelope":envelope
                }
            })
        };

        let no_choices = project_decision(
            &frame(json!({"allowed_channels":["company_os_desktop"],"choices":[]})),
            &allowed,
        )
        .unwrap();
        assert!(!no_choices.can_decide);

        let wrong_channel = project_decision(
            &frame(json!({
                "allowed_channels":["company_console"],
                "choices":[{"id":"approved","label":"Approve","effect":"Continue"}]
            })),
            &allowed,
        )
        .unwrap();
        assert!(!wrong_channel.can_decide);

        let unknown_choice = project_decision(
            &frame(json!({
                "allowed_channels":["company_os_desktop"],
                "choices":[{"id":"force","label":"Force","effect":"Bypass policy"}]
            })),
            &allowed,
        )
        .unwrap();
        assert!(!unknown_choice.can_decide);
        assert!(unknown_choice.choices.is_empty());

        let approved = project_decision(
            &frame(json!({
                "allowed_channels":["company_os_desktop"],
                "choices":[{"id":"approved","label":"Approve","effect":"Continue"}]
            })),
            &allowed,
        )
        .unwrap();
        assert!(approved.can_decide);
        assert_eq!(approved.choices.len(), 1);
        assert_eq!(approved.choices[0].id, "approved");

        let settled = project_decision(
            &json!({
                "id":"22222222-2222-2222-2222-222222222222",
                "node_id":"ship",
                "approval":{
                    "id":approval_id,
                    "status":"approved",
                    "decision_envelope":{
                        "allowed_channels":["company_os_desktop"],
                        "choices":[{"id":"approved","label":"Approve","effect":"Continue"}]
                    },
                    "decision_receipt":{
                        "schema":"hsm.company_os.workflow_decision_receipt.v1",
                        "event_id":"44444444-4444-4444-4444-444444444444",
                        "event_seq":9,
                        "decision":"approved",
                        "decided_by":"owner",
                        "decided_at":"2026-09-06T10:00:00Z",
                        "source_channel":"company_os_desktop",
                        "idempotency_key":"decision-1"
                    }
                }
            }),
            &allowed,
        )
        .unwrap();
        assert!(
            !settled.can_decide,
            "a settled decision cannot remain actionable"
        );
        let receipt = settled.receipt.expect("settled decision receipt");
        assert_eq!(receipt.event_seq, 9);
        assert_eq!(receipt.decided_by, "owner");
    }

    #[test]
    fn dashboard_projection_drops_raw_prompts_payloads_tools_and_credentials() {
        let run_id = "11111111-1111-1111-1111-111111111111";
        let frame_id = "22222222-2222-2222-2222-222222222222";
        let runs = json!({"runs":[{
            "id":run_id,"external_system":"omp","status":"running","started_at":"now",
            "prompt":"raw-prompt-must-not-cross",
            "meta":{"execution_backend":"omp","credentials":{"token":"credential-must-not-cross"}}
        }]});
        let story = json!({
            "schema":"hsm.company_os.run_story.v1",
            "run":{"id":run_id,"status":"running","terminal":false},
            "node_tree":[{"node_key":"work","node_id":"work","node_kind":"task",
                "latest_frame_id":frame_id,"frame_ids":[frame_id]}],
            "frames":[{"id":frame_id,"node_id":"work","node_kind":"task","status":"running",
                "input_payload":{"secret":"payload-must-not-cross"},
                "prompt":"frame-prompt-must-not-cross"}],
            "events":[{"id":"event-1","event_seq":1,"event_type":"tool_call","phase":"runtime",
                "tool_name":"shell","tool_input":{"command":"tool-input-must-not-cross"},
                "payload":{"token":"event-payload-must-not-cross"}}]
        });

        let dashboard = project_dashboard("company", &runs, Some(&story), Some(run_id)).unwrap();
        let serialized = serde_json::to_string(&dashboard).unwrap();
        for forbidden in [
            "raw-prompt-must-not-cross",
            "credential-must-not-cross",
            "payload-must-not-cross",
            "frame-prompt-must-not-cross",
            "tool-input-must-not-cross",
            "event-payload-must-not-cross",
        ] {
            assert!(!serialized.contains(forbidden), "leaked {forbidden}");
        }
    }
}
