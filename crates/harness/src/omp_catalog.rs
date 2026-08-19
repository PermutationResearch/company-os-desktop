//! Credential-free model catalog for the governed OMP picker.
//!
//! OMP's normal models command refreshes its cache and may consult every
//! configured provider. That is the wrong operation for a desktop picker: it
//! can mutate user state, reach unrelated providers, and would require
//! starting a governed run just to populate a menu. Instead we combine a
//! small, provider-qualified subscription catalog with the read-only model
//! metadata OMP has already cached for local servers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use zeron_proto::{Model, ReasoningLevel};

const MAX_MODELS: usize = 32;
const MAX_LOCAL_MODELS: usize = 12;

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

    fn is_local(self) -> bool {
        matches!(self, Self::Local(_))
    }
}

/// Return the compact OMP catalog used by the governed model picker.
pub(crate) fn models() -> Vec<Model> {
    let mut rows = Vec::with_capacity(MAX_MODELS);
    let mut seen = HashSet::new();

    // These are provider-qualified before they reach the UI. The provider is
    // part of the selected id and therefore also part of the Company OS run
    // receipt; it is never inferred from an unqualified label.
    for model in crate::codex::catalog::static_models() {
        add_model(
            &mut rows,
            &mut seen,
            qualify_static(model, ProviderKind::Codex),
        );
    }
    for model in crate::claude::catalog::static_models() {
        add_model(
            &mut rows,
            &mut seen,
            qualify_static(model, ProviderKind::Claude),
        );
    }

    let mut local_count = 0;
    for model in read_cached_models() {
        if model.provider_kind.is_local() {
            if local_count >= MAX_LOCAL_MODELS {
                continue;
            }
            local_count += 1;
        }
        add_model(&mut rows, &mut seen, model.model);
        if rows.len() >= MAX_MODELS - 1 {
            break;
        }
    }

    rows.push(Model {
        id: "default".into(),
        label: "OMP default".into(),
        description: Some("Use the model configured in Oh My Pi".into()),
        reasoning_levels: OMP_REASONING_LEVELS.to_vec(),
        options: Vec::new(),
    });
    rows
}

fn add_model(rows: &mut Vec<Model>, seen: &mut HashSet<String>, model: Model) {
    if rows.len() >= MAX_MODELS - 1 || !valid_model_id(&model.id) || !seen.insert(model.id.clone())
    {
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
    let mut statement = connection.prepare("SELECT provider_id, models FROM model_cache")?;
    let mut rows = Vec::new();
    let cached_rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for cached_row in cached_rows {
        let (provider_id, models) = cached_row?;
        let Some(row_provider_kind) = provider_kind(&provider_id, None) else {
            continue;
        };
        let Ok(models) = serde_json::from_str::<Vec<CachedModel>>(&models) else {
            continue;
        };
        for model in models {
            let model_provider =
                (!model.provider.trim().is_empty()).then(|| model.provider.clone());
            let Some(model_provider_kind) = provider_kind(&provider_id, model_provider.as_deref())
            else {
                continue;
            };
            // A cache row from an unrelated provider must not become a Claude
            // or Codex subscription merely because its model name says so.
            if model_provider_kind != row_provider_kind {
                continue;
            }
            if let Some(model) = qualify_cached(model, model_provider_kind) {
                rows.push(CachedRow {
                    provider_kind: model_provider_kind,
                    model,
                });
            }
        }
    }
    Ok(rows)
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
        let models = models();
        assert!(models.iter().any(|model| {
            model.id == "openai-codex/gpt-5.5" && model.label.contains("Codex subscription")
        }));
        assert!(models.iter().any(|model| {
            model.id == "anthropic/claude-opus-5" && model.label.contains("Claude subscription")
        }));
        assert!(
            models
                .iter()
                .all(|model| model.id == "default" || model.id.contains('/'))
        );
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
