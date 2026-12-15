//! Credential-free model catalog for the governed OMP picker.
//!
//! OMP's normal models command refreshes its cache and may consult every
//! configured provider. That is the wrong operation for a desktop picker: it
//! can mutate user state, reach unrelated providers, and would require
//! starting a governed run just to populate a menu. Instead we read OMP's
//! existing cache without refreshing it. Cached Codex/Claude rows are
//! authoritative; curated subscription rows are used only when that provider
//! has no cache entry.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use zeron_proto::{Model, ReasoningLevel};

const OMP_REASONING_LEVELS: &[ReasoningLevel] = &[
    ReasoningLevel::Minimal,
    ReasoningLevel::Low,
    ReasoningLevel::Medium,
    ReasoningLevel::High,
    ReasoningLevel::XHigh,
    ReasoningLevel::Max,
];

#[derive(Debug, Deserialize)]
struct CachedModel {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    thinking: Option<CachedThinking>,
}

#[derive(Debug, Deserialize)]
struct CachedThinking {
    #[serde(default)]
    efforts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderKind {
    Codex,
    Claude,
    Local(&'static str),
}

impl ProviderKind {
    fn id(self) -> &'static str {
        match self {
            Self::Codex => "openai-codex",
            Self::Claude => "anthropic",
            Self::Local(provider) => provider,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex subscription",
            Self::Claude => "Claude subscription",
            Self::Local("ollama") => "Ollama · local",
            Self::Local("lm-studio") => "LM Studio · local",
            Self::Local("llama.cpp") => "llama.cpp · local",
            Self::Local("vllm") => "vLLM · local",
            Self::Local(_) => "Local model",
        }
    }
}

/// Compose OMP's exact provider-qualified catalog from independently governed
/// model sources. OpenRouter rows are already filtered to free models by the
/// shared discovery seam. Catalog size is a UI concern (search/grouping), not
/// an execution-policy reason to silently discard valid models.
pub(crate) fn models_with_openrouter(openrouter_models: Vec<Model>) -> Vec<Model> {
    models_with_cached_rows(openrouter_models, read_cached_models())
}

fn models_with_cached_rows(
    openrouter_models: Vec<Model>,
    cached_models: Vec<CachedRow>,
) -> Vec<Model> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();

    for model in openrouter_models {
        add_model(&mut rows, &mut seen, model);
    }

    let mut cached_codex = Vec::new();
    let mut cached_claude = Vec::new();
    let mut cached_local = Vec::new();
    for row in cached_models {
        match row.provider_kind {
            ProviderKind::Codex => cached_codex.push(row.model),
            ProviderKind::Claude => cached_claude.push(row.model),
            ProviderKind::Local(_) => cached_local.push(row.model),
        }
    }

    // The provider is part of every selected id and therefore the Company OS
    // receipt. Never union newer standalone-harness rows into an authoritative
    // OMP cache: that would advertise models this installed OMP may not run.
    if cached_codex.is_empty() {
        cached_codex = crate::codex::catalog::static_models()
            .into_iter()
            .map(|model| qualify_static(model, ProviderKind::Codex))
            .collect();
    }
    if cached_claude.is_empty() {
        cached_claude = crate::claude::catalog::static_models()
            .into_iter()
            .map(|model| qualify_static(model, ProviderKind::Claude))
            .collect();
    }
    for model in collapse_dated_alias_rows(cached_codex)
        .into_iter()
        .chain(collapse_dated_alias_rows(cached_claude))
        .chain(cached_local)
    {
        add_model(&mut rows, &mut seen, model);
    }
    rows
}

/// A subscription provider's cache may advertise the same model twice: once
/// under its durable alias (`claude-haiku-4-5`) and once under the dated
/// snapshot the alias currently resolves to (`claude-haiku-4-5-20251001`).
/// Both ids are runnable, so this is not a discard of a distinct model — it
/// keeps the durable alias and drops a dated row only when its alias twin is
/// in the same provider bucket. A dated id with no alias row still renders.
fn collapse_dated_alias_rows(models: Vec<Model>) -> Vec<Model> {
    let ids: HashSet<String> = models.iter().map(|model| model.id.clone()).collect();
    models
        .into_iter()
        .filter(|model| dated_snapshot_alias(&model.id).is_none_or(|alias| !ids.contains(&alias)))
        .collect()
}

/// The durable alias for a `<alias>-YYYYMMDD` dated snapshot id, if the id
/// has that shape.
fn dated_snapshot_alias(id: &str) -> Option<String> {
    let (base, suffix) = id.rsplit_once('-')?;
    (!base.is_empty() && suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| base.to_owned())
}

fn add_model(rows: &mut Vec<Model>, seen: &mut HashSet<String>, model: Model) {
    if !valid_model_id(&model.id) || !seen.insert(model.id.clone()) {
        return;
    }
    rows.push(model);
}

fn qualify_static(mut model: Model, provider: ProviderKind) -> Model {
    model.id = qualify_id(provider.id(), &model.id);
    model.label = format!("{} · {}", model.label, provider.label());
    model.description = Some(format!(
        "{} through Oh My Pi",
        model
            .description
            .take()
            .unwrap_or_else(|| provider.label().to_owned())
    ));
    model.options.clear();
    model
}

fn qualify_cached(cached: CachedModel, provider: ProviderKind) -> Option<Model> {
    if !valid_model_id(&cached.id) || is_non_chat_model(&cached.id, &cached.name) {
        return None;
    }
    let id = qualify_id(provider.id(), &cached.id);
    let label = if cached.name.trim().is_empty() {
        cached.id.clone()
    } else {
        cached.name.trim().to_owned()
    };
    let reasoning_levels = cached
        .thinking
        .as_ref()
        .map(|thinking| {
            thinking
                .efforts
                .iter()
                .filter_map(|effort| reasoning_level(effort))
                .collect::<Vec<_>>()
        })
        .filter(|levels| !levels.is_empty())
        .or_else(|| cached.reasoning.then(|| OMP_REASONING_LEVELS.to_vec()))
        .unwrap_or_default();
    Some(Model {
        id,
        label: format!("{} · {}", label, provider.label()),
        description: Some(format!("Cached {} model for OMP", provider.label())),
        reasoning_levels,
        options: Vec::new(),
        readiness: Default::default(),
    })
}

fn qualify_id(provider: &str, id: &str) -> String {
    let prefix = format!("{}/", provider);
    if id.starts_with(&prefix) {
        id.to_owned()
    } else {
        format!("{}{}", prefix, id)
    }
}

fn valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with('~')
        && !id
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

fn is_non_chat_model(id: &str, name: &str) -> bool {
    let haystack = format!("{} {}", id, name).to_ascii_lowercase();
    ["embedding", "embed", "rerank", "reranker"]
        .iter()
        .any(|needle| haystack.contains(needle))
}

fn reasoning_level(value: &str) -> Option<ReasoningLevel> {
    match value.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some(ReasoningLevel::Minimal),
        "low" => Some(ReasoningLevel::Low),
        "medium" => Some(ReasoningLevel::Medium),
        "high" => Some(ReasoningLevel::High),
        "xhigh" => Some(ReasoningLevel::XHigh),
        "max" => Some(ReasoningLevel::Max),
        "ultra" => Some(ReasoningLevel::Ultra),
        _ => None,
    }
}

fn read_cached_models() -> Vec<CachedRow> {
    // Unit tests compose catalogs from explicit fixture rows. Reading the
    // developer's real OMP cache made their results depend on the machine.
    if cfg!(test) {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for path in model_db_paths() {
        if let Ok(mut cached) = read_cached_models_from_db(&path) {
            rows.append(&mut cached);
        }
    }
    rows.sort_by(|left, right| {
        left.provider_kind
            .id()
            .cmp(right.provider_kind.id())
            .then_with(|| left.model.id.cmp(&right.model.id))
    });
    rows
}

struct CachedRow {
    provider_kind: ProviderKind,
    model: Model,
}

fn read_cached_models_from_db(path: &Path) -> rusqlite::Result<Vec<CachedRow>> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // OMP keeps the old unversioned catalog alongside client-version snapshots.
    // Do not union them: retired models can still pass a subscription probe.
    let schema = connection.prepare("SELECT * FROM model_cache LIMIT 0")?;
    let versioned =
        schema.column_index("updated_at").is_ok() && schema.column_index("authoritative").is_ok();
    let mut statement = connection.prepare(if versioned {
        "SELECT provider_id, models FROM model_cache
         WHERE authoritative = 1 OR provider_id NOT LIKE 'openai-codex%'
         ORDER BY updated_at DESC, provider_id DESC"
    } else {
        "SELECT provider_id, models FROM model_cache"
    })?;
    let mut codex_loaded = false;
    let mut rows = Vec::new();
    let cached_rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for cached_row in cached_rows {
        let (provider_id, models) = cached_row?;
        let provider_id = if versioned && codex_snapshot(&provider_id) {
            "openai-codex"
        } else {
            &provider_id
        };
        let Some(row_provider_kind) = provider_kind(provider_id, None) else {
            continue;
        };
        if row_provider_kind == ProviderKind::Codex && codex_loaded {
            continue;
        }
        let Ok(models) = serde_json::from_str::<Vec<CachedModel>>(&models) else {
            continue;
        };
        for model in models {
            let model_provider =
                (!model.provider.trim().is_empty()).then(|| model.provider.clone());
            let Some(model_provider_kind) = provider_kind(provider_id, model_provider.as_deref())
            else {
                continue;
            };
            // A cache row from an unrelated provider must not become a Claude
            // or Codex subscription merely because its model name says so.
            if model_provider_kind != row_provider_kind {
                continue;
            }
            if model_provider_kind == ProviderKind::Codex && model.id.starts_with("gpt-image-") {
                continue;
            }
            if let Some(model) = qualify_cached(model, model_provider_kind) {
                codex_loaded |= model_provider_kind == ProviderKind::Codex;
                rows.push(CachedRow {
                    provider_kind: model_provider_kind,
                    model,
                });
            }
        }
    }
    Ok(rows)
}

fn codex_snapshot(key: &str) -> bool {
    let Some(suffix) = key.strip_prefix("openai-codex:") else {
        return false;
    };
    let version = suffix.strip_prefix("models-v2:").unwrap_or(suffix);
    let mut parts = version.split('.');
    (0..3).all(|_| parts.next().is_some_and(|s| s.parse::<u32>().is_ok())) && parts.next().is_none()
}

fn provider_kind(provider_id: &str, model_provider: Option<&str>) -> Option<ProviderKind> {
    let inferred_provider = provider_id
        .strip_prefix("ollama:")
        .map(|_| "ollama")
        .unwrap_or(provider_id);
    let provider = model_provider.unwrap_or(inferred_provider).trim();
    match provider {
        "openai-codex" if provider_id == "openai-codex" => Some(ProviderKind::Codex),
        "anthropic" if provider_id == "anthropic" => Some(ProviderKind::Claude),
        "ollama" if provider_id == "ollama" || provider_id.starts_with("ollama:") => {
            Some(ProviderKind::Local("ollama"))
        }
        "lm-studio" if provider_id == "lm-studio" => Some(ProviderKind::Local("lm-studio")),
        "llama.cpp" if provider_id == "llama.cpp" => Some(ProviderKind::Local("llama.cpp")),
        "vllm" if provider_id == "vllm" => Some(ProviderKind::Local("vllm")),
        _ => None,
    }
}

fn model_db_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(agent_dir) =
        std::env::var_os("PI_CODING_AGENT_DIR").filter(|value| !value.is_empty())
    {
        paths.push(PathBuf::from(agent_dir).join("models.db"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        let root = PathBuf::from(home).join(".omp");
        paths.push(root.join("agent/models.db"));
        paths.push(root.join("models.db"));
    }
    paths.sort();
    paths.dedup();
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn catalog_contains_provider_qualified_subscription_rows() {
        let models = models_with_cached_rows(Vec::new(), Vec::new());
        assert!(models.iter().any(|model| {
            model.id == "openai-codex/gpt-5.5" && model.label.contains("Codex subscription")
        }));
        assert!(models.iter().any(|model| {
            model.id == "anthropic/claude-opus-5-5" && model.label.contains("Claude subscription")
        }));
        assert!(models.iter().all(|model| model.id.contains('/')));
    }

    fn cached_row(provider_kind: ProviderKind, id: String) -> CachedRow {
        CachedRow {
            provider_kind,
            model: Model {
                label: format!("{id} · {}", provider_kind.label()),
                id,
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            },
        }
    }

    #[test]
    fn dated_snapshot_rows_collapse_into_their_alias_row() {
        let models = models_with_cached_rows(
            Vec::new(),
            vec![
                cached_row(ProviderKind::Claude, "anthropic/claude-haiku-4-5".into()),
                cached_row(
                    ProviderKind::Claude,
                    "anthropic/claude-haiku-4-5-20251001".into(),
                ),
                cached_row(
                    ProviderKind::Claude,
                    "anthropic/claude-3-haiku-20240307".into(),
                ),
                cached_row(ProviderKind::Codex, "openai-codex/gpt-5.5".into()),
            ],
        );
        let ids = models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>();
        assert!(ids.contains(&"anthropic/claude-haiku-4-5"));
        assert!(!ids.contains(&"anthropic/claude-haiku-4-5-20251001"));
        // A dated id with no alias twin is a distinct model and still renders.
        assert!(ids.contains(&"anthropic/claude-3-haiku-20240307"));
        assert!(ids.contains(&"openai-codex/gpt-5.5"));
    }

    #[test]
    fn catalog_does_not_truncate_any_authoritative_source() {
        let openrouter = (0..40)
            .map(|index| Model {
                id: format!("openrouter/provider/free-{index}:free"),
                label: format!("Free {index}"),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            })
            .collect::<Vec<_>>();
        let mut cached = (0..10)
            .map(|index| {
                cached_row(
                    ProviderKind::Codex,
                    format!("openai-codex/gpt-authoritative-{index}"),
                )
            })
            .collect::<Vec<_>>();
        cached.extend((0..23).map(|index| {
            cached_row(
                ProviderKind::Claude,
                format!("anthropic/claude-authoritative-{index}"),
            )
        }));

        let models = models_with_cached_rows(openrouter, cached);
        assert_eq!(models.len(), 40 + 10 + 23);
        assert_eq!(
            models
                .iter()
                .filter(|model| model.id.starts_with("openrouter/"))
                .count(),
            40
        );
        assert_eq!(
            models
                .iter()
                .filter(|model| model.id.starts_with("openai-codex/"))
                .count(),
            10
        );
        assert_eq!(
            models
                .iter()
                .filter(|model| model.id.starts_with("anthropic/"))
                .count(),
            23
        );
    }

    #[test]
    fn authoritative_cache_replaces_static_fallback_per_provider() {
        let models = models_with_cached_rows(
            Vec::new(),
            vec![
                cached_row(ProviderKind::Codex, "openai-codex/gpt-installed".into()),
                cached_row(ProviderKind::Claude, "anthropic/claude-installed".into()),
            ],
        );

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "openai-codex/gpt-installed");
        assert_eq!(models[1].id, "anthropic/claude-installed");
        assert!(
            !models
                .iter()
                .any(|model| model.id == "openai-codex/gpt-5.6-sol")
        );
        assert!(
            !models
                .iter()
                .any(|model| model.id == "anthropic/claude-fable-5")
        );
    }

    #[test]
    fn governed_catalog_composes_exact_free_openrouter_rows_without_default_ambiguity() {
        let models = models_with_openrouter(vec![Model {
            id: "openrouter/stealth/ox-alpha".into(),
            label: "Ox Alpha · OpenRouter via OMP".into(),
            description: Some("governed free model".into()),
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: Default::default(),
        }]);

        assert!(models.iter().any(|model| {
            model.id == "openrouter/stealth/ox-alpha" && model.label.contains("OpenRouter via OMP")
        }));
        assert!(
            models
                .iter()
                .any(|model| model.id.starts_with("openai-codex/"))
        );
        assert!(
            models
                .iter()
                .any(|model| model.id.starts_with("anthropic/"))
        );
        assert!(models.iter().all(|model| model.id != "default"));
    }

    #[test]
    fn newest_authoritative_codex_catalog_replaces_retired_models() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE model_cache(provider_id TEXT, updated_at INTEGER, authoritative INTEGER, models TEXT);
            INSERT INTO model_cache VALUES
              ('openai-codex', 1, 1, '[{"id":"gpt-retired"}]'),
              ('openai-codex:0.172.0', 2, 1, '[{"id":"gpt-previous"}]'),
              ('openai-codex:models-v2:0.177.4', 3, 1,
                '[{"provider":"openai-codex","id":"gpt-current"},{"id":"gpt-image-2"},{"id":"wrong","provider":"anthropic"}]'),
              ('openai-codex:models-v2:0.178.0', 4, 0, '[{"id":"unconfirmed"}]'),
              ('openai-codex:other', 5, 1, '[{"id":"unrelated"}]');"#,
        )
        .unwrap();
        drop(db);

        let rows = read_cached_models_from_db(&path).unwrap();
        let catalog = models_with_cached_rows(vec![], rows);
        let ids: Vec<_> = catalog
            .iter()
            .map(|m| m.id.as_str())
            .filter(|id| id.starts_with("openai-codex/"))
            .collect();
        assert_eq!(ids, ["openai-codex/gpt-current"]);
    }

    #[test]
    fn read_only_cache_keeps_local_chat_models_and_excludes_unrelated_rows() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("models.db");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE model_cache (
                    provider_id TEXT PRIMARY KEY,
                    models TEXT NOT NULL
                );",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO model_cache(provider_id, models) VALUES (?1, ?2)",
                params![
                    "ollama:local",
                    r#"[{"id":"qwen3:8b","name":"Qwen 3 8B","provider":"ollama","reasoning":true,"thinking":{"efforts":["low","high"]}},{"id":"qwen3-embedding:0.6b","name":"Embedding","provider":"ollama"}]"#
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO model_cache(provider_id, models) VALUES (?1, ?2)",
                params![
                    "google-vertex",
                    r#"[{"id":"claude-opus-5","name":"Claude Opus 5","provider":"google-vertex"}]"#
                ],
            )
            .unwrap();
        drop(connection);

        let rows = read_cached_models_from_db(&database).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model.id, "ollama/qwen3:8b");
        assert_eq!(
            rows[0].model.reasoning_levels,
            vec![ReasoningLevel::Low, ReasoningLevel::High]
        );
    }
}
