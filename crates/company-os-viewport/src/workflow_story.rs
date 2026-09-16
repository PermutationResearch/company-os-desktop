//! Provider-neutral workflow story projected from Company OS.
//!
//! This is the native desktop's one workflow interface. It deliberately hides
//! the server's larger run-story JSON shape, drops prompts/tool inputs, and
//! keeps Company OS as the only execution, approval, and settlement authority.

use serde::{Deserialize, Serialize};

pub const COMPANY_WORKFLOW_DASHBOARD_SCHEMA: &str = "company_os.desktop_workflow_dashboard.v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyWorkflowDashboardProjection {
    pub schema: String,
    pub company_id: String,
    /// Monotonic Company OS cursor for the selected run story. Catalog-only
    /// dashboards use zero until a run is selected.
    #[serde(default)]
    pub revision: i64,
    /// Present on pushed replacements so consumers can detect a missed frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<i64>,
    /// Cached data remains useful during reconnects, but is never presented as
    /// current without this explicit transport state.
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub runs: Vec<WorkflowRunProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_story: Option<CompanyWorkflowStoryProjection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunProjection {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub company_agent_id: Option<String>,
    pub title: String,
    pub status: String,
    pub terminal: bool,
    pub provider: String,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub external_system: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub needs_human: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyWorkflowStoryProjection {
    pub schema: String,
    pub company_id: String,
    pub run: WorkflowRunProjection,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
    #[serde(default)]
    pub result_withheld: bool,
    #[serde(default)]
    pub nodes: Vec<WorkflowNodeProjection>,
    #[serde(default)]
    pub frames: Vec<WorkflowFrameProjection>,
    #[serde(default)]
    pub events: Vec<WorkflowEventProjection>,
    #[serde(default)]
    pub branches: Vec<WorkflowBranchProjection>,
    #[serde(default)]
    pub trace: Vec<WorkflowInspectorItemProjection>,
    #[serde(default)]
    pub conversation: Vec<WorkflowInspectorItemProjection>,
    #[serde(default)]
    pub receipts: Vec<WorkflowInspectorItemProjection>,
    #[serde(default)]
    pub trust: WorkflowTrustVerdictProjection,
    pub controller: WorkflowControllerProjection,
    #[serde(default)]
    pub decisions: Vec<WorkflowDecisionProjection>,
    pub economics: WorkflowEconomicsProjection,
    #[serde(default)]
    pub replay_max_event_seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTrustAxisProjection {
    pub state: String,
    pub label: String,
    #[serde(default)]
    pub reason_codes: Vec<String>,
    #[serde(default)]
    pub evidence_refs: Vec<WorkflowEvidenceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTrustVerdictProjection {
    pub schema: String,
    pub execution_integrity: WorkflowTrustAxisProjection,
    pub outcome_quality: WorkflowTrustAxisProjection,
    pub recommendation: String,
}

impl Default for WorkflowTrustVerdictProjection {
    fn default() -> Self {
        Self {
            schema: "hsm.company_os.trust_verdict.v1".to_owned(),
            execution_integrity: WorkflowTrustAxisProjection {
                state: "unknown".to_owned(),
                label: "Execution integrity is not available from this server revision".to_owned(),
                reason_codes: vec!["trust_projection_missing".to_owned()],
                evidence_refs: Vec::new(),
            },
            outcome_quality: WorkflowTrustAxisProjection {
                state: "not_evaluated".to_owned(),
                label: "Result quality has not been independently evaluated".to_owned(),
                reason_codes: vec!["quality_evidence_missing".to_owned()],
                evidence_refs: Vec::new(),
            },
            recommendation: "Treat execution integrity and result quality as unproven.".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowNodeProjection {
    pub node_key: String,
    pub node_id: String,
    pub node_kind: String,
    pub node_order: i64,
    pub depth: usize,
    pub status: String,
    pub latest_frame_id: String,
    #[serde(default)]
    pub frame_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition_child_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_event_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_event_seq: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowFrameProjection {
    pub frame_id: String,
    pub node_id: String,
    pub node_kind: String,
    pub attempt: i64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_event_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_event_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub output_refs: Vec<WorkflowEvidenceRef>,
    #[serde(default)]
    pub evidence_refs: Vec<WorkflowEvidenceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WorkflowWaitProjection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEventProjection {
    pub event_id: String,
    pub event_seq: i64,
    pub event_type: String,
    pub phase: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_node_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowControllerProjection {
    pub status: String,
    pub outcome: String,
    pub terminal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    pub next_action: String,
    #[serde(default)]
    pub legal_actions: Vec<WorkflowLegalActionProjection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowLegalActionProjection {
    pub action_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub requires_authorization: bool,
    #[serde(default)]
    pub evidence_refs: Vec<WorkflowEvidenceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDecisionProjection {
    pub approval_id: String,
    pub frame_id: String,
    pub node_id: String,
    pub status: String,
    pub risk_domain: String,
    pub risk_level: String,
    pub action_type: String,
    pub policy_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub can_decide: bool,
    #[serde(default)]
    pub presentation_revision: i64,
    #[serde(default)]
    pub subject_digest: String,
    #[serde(default)]
    pub presentation_digest: String,
    #[serde(default)]
    pub request_digest: String,
    #[serde(default)]
    pub audience: Vec<String>,
    #[serde(default)]
    pub allowed_channels: Vec<String>,
    #[serde(default)]
    pub presentation: Vec<WorkflowDecisionBlockProjection>,
    #[serde(default)]
    pub choices: Vec<WorkflowDecisionChoiceProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<WorkflowDecisionReceiptProjection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDecisionBlockProjection {
    pub kind: String,
    #[serde(default)]
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDecisionChoiceProjection {
    pub id: String,
    pub label: String,
    pub effect: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDecisionReceiptProjection {
    pub schema: String,
    pub event_id: String,
    pub event_seq: i64,
    pub decision: String,
    pub decided_by: String,
    pub decided_at: String,
    pub source_channel: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowBranchProjection {
    pub branch_id: String,
    pub label: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_point_event_seq: Option<i64>,
    #[serde(default)]
    pub winner: bool,
    #[serde(default)]
    pub lane: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowInspectorItemProjection {
    pub item_id: String,
    pub kind: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowGraphPlacement {
    pub item_id: String,
    pub item_kind: String,
    pub lane: usize,
    pub layer: usize,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowGraphEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub emphasized: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowGraphLayout {
    pub placements: Vec<WorkflowGraphPlacement>,
    pub edges: Vec<WorkflowGraphEdge>,
    pub lane_count: usize,
}

/// Stable, bounded graph geometry shared by the graph renderer and tests.
/// Frames remain in causal node order; forks occupy deterministic side lanes.
pub fn layout_workflow_graph(story: &CompanyWorkflowStoryProjection) -> WorkflowGraphLayout {
    layout_workflow_graph_parts(&story.nodes, &story.branches)
}

pub fn layout_workflow_graph_parts(
    nodes: &[WorkflowNodeProjection],
    branches: &[WorkflowBranchProjection],
) -> WorkflowGraphLayout {
    const LANE_GUTTER: f32 = 132.0;
    const LAYER_GAP: f32 = 82.0;
    let mut placements = Vec::new();
    let mut edges = Vec::new();
    let mut previous: Option<String> = None;
    for (layer, node) in nodes.iter().enumerate() {
        let lane = node.depth.min(8);
        placements.push(WorkflowGraphPlacement {
            item_id: node.latest_frame_id.clone(),
            item_kind: "frame".into(),
            lane,
            layer,
            x: lane as f32 * LANE_GUTTER,
            y: layer as f32 * LAYER_GAP,
        });
        if let Some(from) = previous.replace(node.latest_frame_id.clone()) {
            edges.push(WorkflowGraphEdge {
                from,
                to: node.latest_frame_id.clone(),
                kind: "sequence".into(),
                emphasized: true,
            });
        }
    }
    let base_layer = nodes.len();
    for (index, branch) in branches.iter().enumerate() {
        let lane = branch.lane.max(index + 1);
        placements.push(WorkflowGraphPlacement {
            item_id: branch.branch_id.clone(),
            item_kind: "branch".into(),
            lane,
            layer: base_layer + index,
            x: lane as f32 * LANE_GUTTER,
            y: (base_layer + index) as f32 * LAYER_GAP,
        });
        if let Some(source) = branch.source_frame_id.clone() {
            edges.push(WorkflowGraphEdge {
                from: source,
                to: branch.branch_id.clone(),
                kind: "fork".into(),
                emphasized: branch.winner,
            });
        }
    }
    WorkflowGraphLayout {
        lane_count: placements.iter().map(|item| item.lane).max().unwrap_or(0) + 1,
        placements,
        edges,
    }
}

pub fn inspector_items_at<'a>(
    items: &'a [WorkflowInspectorItemProjection],
    replay_event_seq: Option<i64>,
    include_future: bool,
) -> Vec<&'a WorkflowInspectorItemProjection> {
    items
        .iter()
        .filter(|item| {
            include_future
                || replay_event_seq.is_none()
                || item
                    .event_seq
                    .is_none_or(|seq| seq <= replay_event_seq.unwrap_or(i64::MAX))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowWaitProjection {
    pub predicate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_evaluation_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<String>,
    #[serde(default)]
    pub evaluation_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEconomicsProjection {
    #[serde(default)]
    pub known: bool,
    #[serde(default)]
    pub prompt_tokens: i64,
    #[serde(default)]
    pub completion_tokens: i64,
    #[serde(default)]
    pub total_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEvidenceRef {
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
}

/// Derive the node state at one historical event without mutating or
/// reinterpreting the server's live state. `None` means follow live.
pub fn node_status_at(node: &WorkflowNodeProjection, event_seq: Option<i64>) -> String {
    let Some(event_seq) = event_seq else {
        return node.status.clone();
    };
    if node.start_event_seq.is_none_or(|start| start > event_seq) {
        return "pending".to_owned();
    }
    if node.end_event_seq.is_some_and(|end| end <= event_seq) {
        return node.status.clone();
    }
    "running".to_owned()
}

/// Human label for any current or future provider/backend identifier. Known
/// lanes are polished; unknown adapters stay visible instead of being dropped.
pub fn provider_display_name(backend: &str, external_system: &str) -> String {
    let raw = if backend.trim().is_empty() {
        external_system.trim()
    } else {
        backend.trim()
    };
    match raw.to_ascii_lowercase().as_str() {
        "pi" | "vendor_cli:pi" => "Pi".to_owned(),
        "omp" | "oh-my-pi" | "vendor_cli:omp" => "OMP".to_owned(),
        "claude" | "claude_code" | "vendor_cli:claude_code" => "Claude Code".to_owned(),
        "codex" | "openai_codex" | "vendor_cli:codex" => "Codex".to_owned(),
        "openrouter" => "Cloud inference".to_owned(),
        "ollama" | "lm_studio" | "local" | "local_model" => "Local model".to_owned(),
        "hsm_native_worker" | "company_react_worker" | "native_hermes" => {
            "Company OS native".to_owned()
        }
        "" => "Provider not recorded".to_owned(),
        other => other
            .split([':', '_', '-'])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut chars = part.chars();
                chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> WorkflowNodeProjection {
        WorkflowNodeProjection {
            node_key: "review".into(),
            node_id: "review".into(),
            node_kind: "review".into(),
            node_order: 1,
            depth: 0,
            status: "success".into(),
            latest_frame_id: "frame-review".into(),
            frame_ids: vec!["frame-review".into()],
            iteration_index: None,
            composition_child_index: None,
            start_event_seq: Some(4),
            end_event_seq: Some(9),
        }
    }

    #[test]
    fn replay_status_is_derived_without_changing_live_status() {
        let node = node();
        assert_eq!(node_status_at(&node, Some(3)), "pending");
        assert_eq!(node_status_at(&node, Some(4)), "running");
        assert_eq!(node_status_at(&node, Some(8)), "running");
        assert_eq!(node_status_at(&node, Some(9)), "success");
        assert_eq!(node_status_at(&node, None), "success");
    }

    #[test]
    fn provider_labels_cover_governed_and_open_ended_lanes() {
        assert_eq!(provider_display_name("vendor_cli:codex", ""), "Codex");
        assert_eq!(
            provider_display_name("vendor_cli:claude_code", ""),
            "Claude Code"
        );
        assert_eq!(provider_display_name("pi", ""), "Pi");
        assert_eq!(provider_display_name("omp", ""), "OMP");
        assert_eq!(provider_display_name("openrouter", ""), "Cloud inference");
        assert_eq!(provider_display_name("ollama", ""), "Local model");
        assert_eq!(
            provider_display_name("future_adapter", ""),
            "Future Adapter"
        );
    }

    #[test]
    fn inspector_scope_hides_future_evidence_until_explicitly_revealed() {
        let items = vec![
            WorkflowInspectorItemProjection {
                item_id: "early".into(),
                kind: "trace".into(),
                title: "Early".into(),
                summary: "visible".into(),
                event_seq: Some(2),
                timestamp: None,
                digest: None,
            },
            WorkflowInspectorItemProjection {
                item_id: "future".into(),
                kind: "trace".into(),
                title: "Future".into(),
                summary: "spoiler".into(),
                event_seq: Some(9),
                timestamp: None,
                digest: None,
            },
        ];
        assert_eq!(inspector_items_at(&items, Some(4), false).len(), 1);
        assert_eq!(inspector_items_at(&items, Some(4), true).len(), 2);
        assert_eq!(inspector_items_at(&items, None, false).len(), 2);
    }

    #[test]
    fn branch_layout_assigns_stable_side_lanes_and_emphasizes_winner() {
        let nodes = vec![node()];
        let branches = vec![WorkflowBranchProjection {
            branch_id: "branch-a".into(),
            label: "A".into(),
            state: "selected".into(),
            branch_run_id: Some("run-a".into()),
            source_frame_id: Some("frame-review".into()),
            fork_point_event_seq: Some(5),
            winner: true,
            lane: 2,
        }];
        let layout = layout_workflow_graph_parts(&nodes, &branches);
        assert_eq!(layout.lane_count, 3);
        assert_eq!(layout.placements[1].lane, 2);
        assert!(
            layout
                .edges
                .iter()
                .any(|edge| { edge.kind == "fork" && edge.to == "branch-a" && edge.emphasized })
        );
    }
}
