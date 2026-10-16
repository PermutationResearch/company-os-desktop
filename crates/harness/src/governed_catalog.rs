//! The model catalog seam for governed harness compositions.
//!
//! Callers choose only a harness and provide the already-filtered free
//! OpenRouter discovery result. This module owns every other catalog rule:
//! provider-qualified identity, harness compatibility, source ordering,
//! deduplication, and fallback policy. The selected id remains the immutable
//! source/model portion of the Company OS receipt; harness labels are only
//! presentation.

use std::collections::HashSet;

use zeron_proto::{Model, ModelOption, ModelOptionChoice, ReasoningLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GovernedHarness {
    OpenRouter,
    Pi,
    Omp,
}

const PI_REASONING_LEVELS: &[ReasoningLevel] = &[
    ReasoningLevel::Minimal,
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
    ReasoningLevel::XHigh,
    ReasoningLevel::Max,
];

/// Compose every model the selected installed harness is known to execute.
///
/// OpenRouter discovery is authoritative for the remote free-model source.
/// Pi's subscription rows are an explicit snapshot of the built-in registry
/// shipped by the supported Pi runtime. OMP delegates subscription discovery
/// to its read-only cache adapter and uses curated rows only when that source
/// has no authoritative cache entry.
pub(crate) fn catalog_for_harness(
    harness: GovernedHarness,
    discovered_openrouter: Vec<Model>,
) -> Vec<Model> {
    let models = match harness {
        GovernedHarness::OpenRouter => openrouter_catalog(discovered_openrouter),
        GovernedHarness::Pi => pi_catalog(discovered_openrouter),
        GovernedHarness::Omp => crate::omp_catalog::models_with_openrouter(
            qualified_openrouter_catalog(discovered_openrouter, "OMP"),
        ),
    };
    models.into_iter().map(with_governed_options).collect()
}

/// Company OS executes through the governed OMP runtime, so its picker offers
/// every model OMP can run (subscription, local, and OpenRouter rows) behind
/// the Company OS policy rows, which stay first so the default is unchanged.
pub(crate) fn company_os_catalog(
    policy: Vec<Model>,
    discovered_openrouter: Vec<Model>,
) -> Vec<Model> {
    let mut seen = HashSet::new();
    policy
        .into_iter()
        .chain(catalog_for_harness(
            GovernedHarness::Omp,
            discovered_openrouter,
        ))
        .filter(|model| seen.insert(model.id.clone()))
        .map(with_governed_options)
        .collect()
}

fn with_governed_options(mut model: Model) -> Model {
    if !model
        .options
        .iter()
        .any(|option| option.id == "company_os_allow_subagents")
    {
        model.options.push(ModelOption {
            id: "company_os_allow_subagents".into(),
            label: "Governed subagents".into(),
            choices: vec![
                ModelOptionChoice {
                    id: "off".into(),
                    label: "Off".into(),
                },
                ModelOptionChoice {
                    id: "on".into(),
                    label: "Allow for this run".into(),
                },
            ],
            default_choice: "off".into(),
        });
    }
    model
}

/// Apply the Company OS-only run controls to a static provider catalog. Direct
/// and development catalogs intentionally never call this helper.
pub(crate) fn governed_static_catalog(models: Vec<Model>) -> Vec<Model> {
    models.into_iter().map(with_governed_options).collect()
}

pub(crate) fn free_router_model(label: &str) -> Model {
    with_governed_options(Model {
        id: "openrouter/free".into(),
        label: label.into(),
        description: Some(
            "OpenRouter's durable zero-cost router with Company OS-scoped MCP tools and receipts"
                .into(),
        ),
        reasoning_levels: Vec::new(),
        options: Vec::new(),
        readiness: Default::default(),
    })
}

/// Pinned paid route with a measured OpenRouter prompt-cache hit. OMP's model
/// selector requires the `openrouter/` provider prefix; the provider receives
/// `openai/gpt-4.1-mini`. Keep this an explicit choice, never the default.
pub(crate) fn cache_evidenced_openrouter_model() -> Model {
    Model {
        id: "openrouter/openai/gpt-4.1-mini".into(),
        label: "GPT-4.1 mini · paid cache route".into(),
        description: Some(
            "Paid OpenRouter model. A synthetic repeated request showed provider cache hits; actual Zeron turns depend on their prompt prefix and provider reporting."
                .into(),
        ),
        reasoning_levels: Vec::new(),
        options: Vec::new(),
        readiness: Default::default(),
    }
}

fn openrouter_catalog(discovered: Vec<Model>) -> Vec<Model> {
    let mut seen = HashSet::new();
    let mut models = vec![free_router_model("Free Models Router")];
    seen.insert(models[0].id.clone());
    for mut model in discovered {
        if model.id.trim().is_empty() || !seen.insert(model.id.clone()) {
            continue;
        }
        model.description = Some(
            "Free OpenRouter model through Company OS-scoped tools, approvals, and receipts".into(),
        );
        models.push(model);
    }
    models[1..].sort_by(|left, right| {
        left.label
            .to_ascii_lowercase()
            .cmp(&right.label.to_ascii_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    models
}

fn qualified_openrouter_catalog(discovered: Vec<Model>, harness_label: &str) -> Vec<Model> {
    openrouter_catalog(discovered)
        .into_iter()
        .map(|mut model| {
            model.id = format!("openrouter/{}", model.id);
            model.label = format!("{} · OpenRouter via {harness_label}", model.label);
            model.description = Some(format!(
                "Exact free OpenRouter model through the governed {harness_label} harness and Company OS MCP tools"
            ));
            model
        })
        .collect()
}

/// The visible OpenRouter Company OS slot executes through OMP's compatible
/// ACP runtime, so its model ids must use OMP's `provider/model` shape while
/// retaining an OpenRouter-only catalog.
pub(crate) fn openrouter_via_omp_catalog(discovered: Vec<Model>) -> Vec<Model> {
    qualified_openrouter_catalog(discovered, "OMP")
}

/// Pi 0.70.2's built-in `@mariozechner/pi-ai` registry. These rows are kept
/// separate from the standalone Codex/Claude catalogs because those runtimes
/// can move ahead independently and advertising one of their future models
/// through Pi would create a display-only composition.
///
/// The names and reasoning bits are generated upstream in
/// `@mariozechner/pi-ai/dist/models.generated.js`. Updating the supported Pi
/// runtime requires updating this snapshot and the exact-set regression below
/// in the same change.
const PI_CODEX_MODELS: &[(&str, &str, bool)] = &[
    ("gpt-5.1", "GPT-5.1", true),
    ("gpt-5.1-codex-max", "GPT-5.1 Codex Max", true),
    ("gpt-5.1-codex-mini", "GPT-5.1 Codex Mini", true),
    ("gpt-5.2", "GPT-5.2", true),
    ("gpt-5.2-codex", "GPT-5.2 Codex", true),
    ("gpt-5.3-codex", "GPT-5.3 Codex", true),
    ("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark", true),
    ("gpt-5.4", "GPT-5.4", true),
    ("gpt-5.4-mini", "GPT-5.4 Mini", true),
    ("gpt-5.5", "GPT-5.5", true),
];

const PI_CLAUDE_MODELS: &[(&str, &str, bool)] = &[
    ("claude-3-5-haiku-20241022", "Claude Haiku 3.5", false),
    (
        "claude-3-5-haiku-latest",
        "Claude Haiku 3.5 (latest)",
        false,
    ),
    ("claude-3-5-sonnet-20240620", "Claude Sonnet 3.5", false),
    ("claude-3-5-sonnet-20241022", "Claude Sonnet 3.5 v2", false),
    ("claude-3-7-sonnet-20250219", "Claude Sonnet 3.7", true),
    ("claude-3-haiku-20240307", "Claude Haiku 3", false),
    ("claude-3-opus-20240229", "Claude Opus 3", false),
    ("claude-3-sonnet-20240229", "Claude Sonnet 3", false),
    ("claude-haiku-4-5", "Claude Haiku 4.5 (latest)", true),
    ("claude-haiku-4-5-20251001", "Claude Haiku 4.5", true),
    ("claude-opus-4-0", "Claude Opus 4 (latest)", true),
    ("claude-opus-4-1", "Claude Opus 4.1 (latest)", true),
    ("claude-opus-4-1-20250805", "Claude Opus 4.1", true),
    ("claude-opus-4-20250514", "Claude Opus 4", true),
    ("claude-opus-4-5", "Claude Opus 4.5 (latest)", true),
    ("claude-opus-4-5-20251101", "Claude Opus 4.5", true),
    ("claude-opus-4-6", "Claude Opus 4.6", true),
    ("claude-opus-4-7", "Claude Opus 4.7", true),
    ("claude-sonnet-4-0", "Claude Sonnet 4 (latest)", true),
    ("claude-sonnet-4-20250514", "Claude Sonnet 4", true),
    ("claude-sonnet-4-5", "Claude Sonnet 4.5 (latest)", true),
    ("claude-sonnet-4-5-20250929", "Claude Sonnet 4.5", true),
    ("claude-sonnet-4-6", "Claude Sonnet 4.6", true),
];

fn pi_catalog(discovered_openrouter: Vec<Model>) -> Vec<Model> {
    let mut models = qualified_openrouter_catalog(discovered_openrouter, "Pi");
    models.extend(PI_CODEX_MODELS.iter().map(|&(id, label, reasoning)| {
        pi_subscription_model("openai-codex", id, label, reasoning)
    }));
    models.extend(
        PI_CLAUDE_MODELS.iter().map(|&(id, label, reasoning)| {
            pi_subscription_model("anthropic", id, label, reasoning)
        }),
    );
    models
}

fn pi_subscription_model(provider: &str, id: &str, label: &str, reasoning: bool) -> Model {
    let source = match provider {
        "openai-codex" => "Codex",
        "anthropic" => "Claude",
        _ => "Subscription",
    };
    Model {
        id: format!("{provider}/{id}"),
        label: format!("{label} · {source} subscription via Pi"),
        description: Some(format!(
            "Exact {source} subscription model through Pi with Company OS tools and receipts"
        )),
        reasoning_levels: reasoning
            .then(|| PI_REASONING_LEVELS.to_vec())
            .unwrap_or_default(),
        options: Vec::new(),
        readiness: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_os_catalog_offers_every_omp_model_behind_the_policy_rows() {
        let policy = vec![
            free_router_model("Company OS policy"),
            cache_evidenced_openrouter_model(),
        ];
        let discovered = vec![Model {
            id: "nvidia/nemotron-3-super-120b-a12b:free".into(),
            label: "Nemotron 3 Super".into(),
            description: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: Default::default(),
        }];
        let omp = catalog_for_harness(GovernedHarness::Omp, discovered.clone());
        let models = company_os_catalog(policy, discovered);

        assert_eq!(
            models[0].label, "Company OS policy",
            "policy stays the default"
        );
        assert_eq!(models[1].id, "openrouter/openai/gpt-4.1-mini");
        let ids = models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>();
        for row in &omp {
            assert!(ids.contains(&row.id.as_str()), "missing OMP row {}", row.id);
        }
        assert!(ids.contains(&"openrouter/nvidia/nemotron-3-super-120b-a12b:free"));
        let unique = ids.iter().collect::<HashSet<_>>();
        assert_eq!(
            unique.len(),
            ids.len(),
            "catalog ids must be unique: {ids:?}"
        );
        assert!(
            models.iter().all(|model| model
                .options
                .iter()
                .any(|o| o.id == "company_os_allow_subagents")),
            "every Company OS row carries the governed run controls"
        );
    }

    #[test]
    fn company_os_accepts_omp_subscription_models() {
        let model = crate::runtime_policy::canonical_governed_model(
            zeron_proto::HarnessId::CompanyOs,
            Some("openai-codex/gpt-5.6-sol"),
        );
        assert_eq!(model.as_deref(), Ok("openai-codex/gpt-5.6-sol"));
    }

    #[test]
    fn pi_catalog_is_the_complete_supported_runtime_registry() {
        let models = catalog_for_harness(GovernedHarness::Pi, Vec::new());
        let codex = models
            .iter()
            .filter(|model| model.id.starts_with("openai-codex/"))
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>();
        let claude = models
            .iter()
            .filter(|model| model.id.starts_with("anthropic/"))
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>();

        assert_eq!(codex.len(), 10);
        assert_eq!(claude.len(), 23);
        assert!(codex.contains(&"openai-codex/gpt-5.1"));
        assert!(codex.contains(&"openai-codex/gpt-5.3-codex"));
        assert!(codex.contains(&"openai-codex/gpt-5.5"));
        assert!(claude.contains(&"anthropic/claude-3-opus-20240229"));
        assert!(claude.contains(&"anthropic/claude-opus-4-7"));
        assert!(claude.contains(&"anthropic/claude-sonnet-4-6"));
        assert!(models.iter().all(|model| model.id != "default"));
        assert!(models.iter().all(|model| {
            model
                .options
                .iter()
                .any(|option| option.id == "company_os_allow_subagents")
        }));
    }

    #[test]
    fn composition_keeps_every_discovered_free_openrouter_model() {
        let discovered = (0..40)
            .map(|index| Model {
                id: format!("provider/free-{index}:free"),
                label: format!("Free {index}"),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            })
            .collect::<Vec<_>>();
        let models = catalog_for_harness(GovernedHarness::Pi, discovered);
        let openrouter_count = models
            .iter()
            .filter(|model| model.id.starts_with("openrouter/"))
            .count();

        // Forty discovered rows plus the durable free-router fallback row.
        assert_eq!(openrouter_count, 41);
        assert_eq!(models.len(), 41 + 10 + 23);
    }

    #[test]
    fn retired_ox_alpha_is_never_advertised_as_the_free_fallback() {
        let direct = catalog_for_harness(GovernedHarness::OpenRouter, Vec::new());
        let omp = openrouter_via_omp_catalog(Vec::new());

        assert_eq!(direct[0].id, "openrouter/free");
        assert_eq!(omp[0].id, "openrouter/openrouter/free");
        assert!(direct.iter().all(|model| !model.id.contains("ox-alpha")));
        assert!(omp.iter().all(|model| !model.id.contains("ox-alpha")));
    }

    #[test]
    fn governed_subscription_catalogs_expose_delegation_off_by_default() {
        let claude = governed_static_catalog(crate::claude::catalog::static_models());
        let codex = governed_static_catalog(crate::codex::catalog::static_models());

        for model in claude.iter().chain(codex.iter()) {
            let option = model
                .options
                .iter()
                .find(|option| option.id == "company_os_allow_subagents")
                .expect("governed subscription model has delegation option");
            assert_eq!(option.default_choice, "off");
            assert!(option.choices.iter().any(|choice| choice.id == "on"));
        }
    }

    #[test]
    fn direct_subscription_catalogs_do_not_expose_company_os_controls() {
        for model in crate::claude::catalog::static_models()
            .into_iter()
            .chain(crate::codex::catalog::static_models())
        {
            assert!(
                model
                    .options
                    .iter()
                    .all(|option| option.id != "company_os_allow_subagents")
            );
        }
    }
}
