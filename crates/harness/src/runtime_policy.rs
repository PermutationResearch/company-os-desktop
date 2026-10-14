//! Selection policy for provider runtimes.
//!
//! Provider names are a presentation choice; the execution lane is the trust
//! decision. Company OS Desktop always uses the Company OS broker. Direct
//! constructors remain available to isolated crate tests, never to the
//! production desktop policy.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use zeron_proto::{HarnessId, Model, ModelReadiness};

use crate::HarnessExecutionLane;

pub const RUNTIME_MODE_ENV: &str = "COMPANY_OS_DESKTOP_RUNTIME";
pub const PROVIDER_BROKER_EXECUTABLE_ENV: &str = "COMPANY_OS_PROVIDER_BROKER_EXECUTABLE";
pub const PROVIDER_BROKER_NAME: &str = "company-os-provider-broker";
/// OMP's provider id for ChatGPT/Codex-backed models. This is a model
/// provider selection inside the Pi/OMP agent loop, not the separate Codex
/// ACP runtime represented by [`HarnessId::Codex`].
pub const OMP_CODEX_PROVIDER: &str = "openai-codex";
pub const PROVIDER_READINESS_SCHEMA_V1: &str = "hsm.company_os.provider_readiness.v1";
pub const PROVIDER_READINESS_BATCH_SCHEMA_V1: &str = "hsm.company_os.provider_readiness_batch.v1";
// A readiness invocation may have to cold-build the typed broker target when
// the desktop was installed without a pre-warmed command-runner cache. Keep
// the host probe and the registry operation deadline aligned so that a slow
// first launch is reported as an ordinary unknown readiness state instead of
// cancelling every model row at the original 30-second boundary.
const PROVIDER_READINESS_TIMEOUT: Duration = Duration::from_secs(90);
const PROVIDER_READINESS_UNAVAILABLE_MESSAGE: &str =
    "Model availability check is temporarily unavailable";
/// How long a `Ready` observed by the picker may stand in for a turn's own
/// pre-admission probe. The admitted broker launch probes again and refuses an
/// exhausted quota itself, so this only skips a duplicate round trip (a quota
/// call through the provider, several seconds) in front of every turn. Same
/// window as the broker's own readiness cache.
const RECENT_READY_WINDOW: Duration = Duration::from_secs(300);

type ReadinessKey = (PathBuf, String, String);

static RECENT_READY: LazyLock<Mutex<HashMap<ReadinessKey, Instant>>> =
    LazyLock::new(Default::default);

fn remember_readiness(broker: &Path, harness: &str, group: &str, readiness: &ModelReadiness) {
    let key = (broker.to_path_buf(), harness.to_owned(), group.to_owned());
    let mut recent = RECENT_READY
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if matches!(readiness, ModelReadiness::Ready) {
        recent.insert(key, Instant::now());
    } else {
        recent.remove(&key);
    }
}

fn recently_ready(broker: &Path, harness: &str, group: &str) -> bool {
    let key = (broker.to_path_buf(), harness.to_owned(), group.to_owned());
    RECENT_READY
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(&key)
        .is_some_and(|at| at.elapsed() <= RECENT_READY_WINDOW)
}

/// Readiness gate in front of one governed turn: a recent `Ready` for the
/// model's quota family is reused, anything else is probed now.
pub async fn turn_model_readiness(broker: &Path, harness: &str, model: &str) -> ModelReadiness {
    let group = readiness_group(harness, model);
    if recently_ready(broker, harness, &group) {
        return ModelReadiness::Ready;
    }
    let readiness = probe_model_readiness(broker, harness, model).await;
    remember_readiness(broker, harness, &group, &readiness);
    readiness
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadinessStatus {
    Ready,
    LoginRequired,
    QuotaExhausted,
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderReadinessReport {
    schema: String,
    harness: String,
    model: String,
    status: ReadinessStatus,
    message: String,
    retry_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderReadinessBatch {
    schema: String,
    harness: String,
    reports: Vec<ProviderReadinessBatchReport>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderReadinessBatchReport {
    model: String,
    status: ReadinessStatus,
    message: String,
    retry_at: Option<String>,
}

fn parse_provider_readiness(
    body: &str,
    expected_harness: &str,
    expected_model: &str,
) -> Result<ModelReadiness, String> {
    let report: ProviderReadinessReport = serde_json::from_str(body)
        .map_err(|error| format!("provider readiness returned invalid JSON: {error}"))?;
    if report.schema != PROVIDER_READINESS_SCHEMA_V1 {
        return Err("provider readiness schema is unsupported".into());
    }
    if report.harness != expected_harness || report.model != expected_model {
        return Err("provider readiness identity contradicts the requested composition".into());
    }
    if report.message.trim().is_empty() || report.message.len() > 512 {
        return Err("provider readiness message is missing or malformed".into());
    }
    Ok(match report.status {
        ReadinessStatus::Ready => ModelReadiness::Ready,
        ReadinessStatus::LoginRequired => ModelReadiness::LoginRequired {
            message: report.message,
        },
        ReadinessStatus::QuotaExhausted => ModelReadiness::QuotaExhausted {
            message: report.message,
            retry_at: report.retry_at,
        },
        ReadinessStatus::Unknown => ModelReadiness::Unknown {
            message: report.message,
        },
    })
}

/// Probe one exact governed model+harness composition without admitting a
/// Company OS run. The broker emits only typed redacted readiness metadata.
pub async fn probe_model_readiness(broker: &Path, harness: &str, model: &str) -> ModelReadiness {
    let mut command = tokio::process::Command::new(broker);
    command.args(["--readiness", harness, "--model", model]);
    crate::compose_child_path(&mut command, broker);
    let output = match tokio::time::timeout(PROVIDER_READINESS_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(_)) => {
            return ModelReadiness::Unknown {
                message: PROVIDER_READINESS_UNAVAILABLE_MESSAGE.into(),
            };
        }
        Ok(Err(_)) => {
            return ModelReadiness::Unknown {
                message: PROVIDER_READINESS_UNAVAILABLE_MESSAGE.into(),
            };
        }
        Err(_) => {
            return ModelReadiness::Unknown {
                message: PROVIDER_READINESS_UNAVAILABLE_MESSAGE.into(),
            };
        }
    };
    parse_provider_readiness(
        String::from_utf8_lossy(&output.stdout).trim(),
        harness,
        model,
    )
    .unwrap_or_else(|message| ModelReadiness::Unknown { message })
}

async fn probe_model_readiness_batch(
    broker: &Path,
    harness: &str,
    models: &[String],
) -> Result<BTreeMap<String, ModelReadiness>, String> {
    let model_csv = models.join(",");
    let mut command = tokio::process::Command::new(broker);
    command.args(["--readiness-batch", harness, "--models", &model_csv]);
    crate::compose_child_path(&mut command, broker);
    let output = tokio::time::timeout(PROVIDER_READINESS_TIMEOUT, command.output())
        .await
        .map_err(|_| "Provider readiness batch probe timed out".to_owned())?
        .map_err(|error| format!("Provider readiness batch probe could not start: {error}"))?;
    if !output.status.success() {
        return Err("Provider readiness batch probe failed".into());
    }
    let batch: ProviderReadinessBatch = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("provider readiness batch returned invalid JSON: {error}"))?;
    if batch.schema != PROVIDER_READINESS_BATCH_SCHEMA_V1 || batch.harness != harness {
        return Err("provider readiness batch identity is unsupported".into());
    }
    let expected = models
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let mut readiness = BTreeMap::new();
    for report in batch.reports {
        if !expected.contains(&report.model)
            || report.message.trim().is_empty()
            || report.message.len() > 512
            || readiness.contains_key(&report.model)
        {
            return Err("provider readiness batch report is malformed".into());
        }
        let value = match report.status {
            ReadinessStatus::Ready => ModelReadiness::Ready,
            ReadinessStatus::LoginRequired => ModelReadiness::LoginRequired {
                message: report.message,
            },
            ReadinessStatus::QuotaExhausted => ModelReadiness::QuotaExhausted {
                message: report.message,
                retry_at: report.retry_at,
            },
            ReadinessStatus::Unknown => ModelReadiness::Unknown {
                message: report.message,
            },
        };
        readiness.insert(report.model, value);
    }
    if readiness
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        != expected
    {
        return Err("provider readiness batch omitted a requested model".into());
    }
    Ok(readiness)
}

fn readiness_group(harness: &str, model: &str) -> String {
    let (provider, provider_model) = model
        .split_once('/')
        .map(|(provider, model)| (provider.to_ascii_lowercase(), model))
        .unwrap_or_else(|| {
            (
                match harness {
                    "codex" => OMP_CODEX_PROVIDER.into(),
                    "claude-code" => "anthropic".into(),
                    "openrouter" => "openrouter".into(),
                    _ => harness.to_ascii_lowercase(),
                },
                model,
            )
        });
    if provider == "anthropic" {
        let normalized_model = provider_model.to_ascii_lowercase();
        let family = ["fable", "opus", "sonnet", "haiku"]
            .into_iter()
            .find(|family| normalized_model.contains(family))
            .unwrap_or(provider_model);
        return format!("{provider}:{family}");
    }
    provider
}

/// Decorate the picker catalog with one readiness probe per distinct quota
/// family. Anthropic credentials are shared while some limits are scoped to a
/// model family, so Fable, Opus, Sonnet, and Haiku must not share one result.
pub async fn decorate_model_readiness(
    broker: &Path,
    harness: &str,
    mut models: Vec<Model>,
) -> Vec<Model> {
    let mut representatives = BTreeMap::<String, String>::new();
    for model in &models {
        representatives
            .entry(readiness_group(harness, &model.id))
            .or_insert_with(|| model.id.clone());
    }
    let probes = representatives
        .iter()
        .filter(|(group, _)| !group.starts_with("anthropic:"))
        .map(|(group, model)| async move {
            (
                group.clone(),
                probe_model_readiness(broker, harness, model).await,
            )
        })
        .collect::<Vec<_>>();
    let mut readiness = futures::future::join_all(probes)
        .await
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let anthropic = representatives
        .iter()
        .filter(|(group, _)| group.starts_with("anthropic:"))
        .collect::<Vec<_>>();
    if harness == "claude-code" && !anthropic.is_empty() {
        // Anthropic exposes one account snapshot containing both general and
        // model-scoped limits, and rate-limits repeated usage requests. Ask the
        // broker once, then map its typed per-model reports back to families.
        let requested = anthropic
            .iter()
            .map(|(_, model)| (*model).clone())
            .collect::<Vec<_>>();
        match probe_model_readiness_batch(broker, harness, &requested).await {
            Ok(batch) => {
                for (group, model) in anthropic {
                    if let Some(value) = batch.get(model) {
                        readiness.insert(group.clone(), value.clone());
                    }
                }
            }
            Err(message) => {
                for (group, _) in anthropic {
                    readiness.insert(
                        group.clone(),
                        ModelReadiness::Unknown {
                            message: message.clone(),
                        },
                    );
                }
            }
        }
    } else {
        for (group, model) in anthropic {
            readiness.insert(
                group.clone(),
                probe_model_readiness(broker, harness, model).await,
            );
        }
    }
    for (group, value) in &readiness {
        remember_readiness(broker, harness, group, value);
    }
    for model in &mut models {
        if let Some(value) = readiness.get(&readiness_group(harness, &model.id)) {
            model.readiness = value.clone();
        }
    }
    models
}

pub fn unavailable_readiness_message(readiness: &ModelReadiness) -> Option<String> {
    match readiness {
        ModelReadiness::LoginRequired { message } => Some(message.clone()),
        ModelReadiness::QuotaExhausted { message, retry_at } => Some(match retry_at {
            Some(retry_at) => format!("{message} until {retry_at}"),
            None => message.clone(),
        }),
        ModelReadiness::Ready | ModelReadiness::Unknown { .. } => None,
    }
}

/// The provider/runtime combinations the desktop knows how to admit. A
/// provider is a selectable *runtime*, not another governance layer: the
/// Company OS broker owns identity, policy, tools, approvals, and receipts
/// before the provider starts. `supports_nested_provider` is intentionally
/// false for every row; the desktop does not silently treat one provider's
/// ACP runtime as a second governed runtime. OMP's model provider selection is
/// a separate, explicitly represented composition below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapability {
    pub provider: HarnessId,
    pub broker_name: &'static str,
    pub supports_company_os: bool,
    pub supports_local_development: bool,
    pub supports_nested_provider: bool,
}

pub const PROVIDER_CAPABILITIES: &[ProviderCapability] = &[
    ProviderCapability {
        provider: HarnessId::ClaudeCode,
        broker_name: "claude-code",
        supports_company_os: true,
        supports_local_development: false,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Codex,
        broker_name: "codex",
        supports_company_os: true,
        supports_local_development: false,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Pi,
        broker_name: "pi",
        supports_company_os: true,
        supports_local_development: false,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Omp,
        broker_name: "omp",
        supports_company_os: true,
        supports_local_development: false,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::OpenRouter,
        broker_name: "openrouter",
        supports_company_os: true,
        supports_local_development: false,
        supports_nested_provider: false,
    },
];

fn lane_for_runtime_mode(_requested: Option<&str>) -> HarnessExecutionLane {
    HarnessExecutionLane::CompanyOsBroker
}

/// Resolve the desktop's execution lane. The legacy environment variable is
/// deliberately ignored so an old launch configuration cannot bypass Company
/// OS admission, policy, scoped tools, approvals, memory, or receipts.
pub fn configured_lane() -> HarnessExecutionLane {
    let requested = std::env::var(RUNTIME_MODE_ENV).ok();
    lane_for_runtime_mode(requested.as_deref().map(str::trim))
}

/// Provider identities admitted by Company OS Desktop. Every listed adapter
/// crosses the broker; direct/local constructors are not desktop provider
/// slots and cannot enter the production registry.
pub const fn brokered_provider(id: HarnessId) -> bool {
    match id {
        HarnessId::ClaudeCode
        | HarnessId::Codex
        | HarnessId::Pi
        | HarnessId::Omp
        | HarnessId::OpenRouter => true,
        _ => false,
    }
}

pub const fn broker_provider_name(id: HarnessId) -> Option<&'static str> {
    match id {
        HarnessId::ClaudeCode => Some("claude-code"),
        HarnessId::Codex => Some("codex"),
        HarnessId::Pi => Some("pi"),
        HarnessId::Omp => Some("omp"),
        HarnessId::OpenRouter => Some("openrouter"),
        _ => None,
    }
}

pub const fn provider_capability(id: HarnessId) -> Option<ProviderCapability> {
    match id {
        HarnessId::ClaudeCode => Some(PROVIDER_CAPABILITIES[0]),
        HarnessId::Codex => Some(PROVIDER_CAPABILITIES[1]),
        HarnessId::Pi => Some(PROVIDER_CAPABILITIES[2]),
        HarnessId::Omp => Some(PROVIDER_CAPABILITIES[3]),
        HarnessId::OpenRouter => Some(PROVIDER_CAPABILITIES[4]),
        _ => None,
    }
}

/// Canonicalize a model selected for OMP's ACP `model` config option.
///
/// OMP speaks in `provider/model` values. New picker rows already use that
/// shape; the unqualified aliases keep older saved chats usable. We only
/// infer the Codex provider for the well-known Codex model family and leave
/// every other unqualified value to OMP's own default-provider resolution.
pub fn canonical_omp_model(model: &str) -> String {
    let model = model.trim();
    if model.is_empty() || model.contains('/') {
        return model.to_owned();
    }
    let lower = model.to_ascii_lowercase();
    if lower == "codex" {
        return format!("{OMP_CODEX_PROVIDER}/gpt-5.5");
    }
    if lower.starts_with("gpt-") {
        return format!("{OMP_CODEX_PROVIDER}/{model}");
    }
    model.to_owned()
}

/// Resolve the exact model identity admitted for a governed composition.
/// Empty and `default` selections are refused because neither can be proven
/// to match the model eventually selected by a multi-provider harness.
pub fn canonical_governed_model(harness: HarnessId, model: Option<&str>) -> Result<String, String> {
    validate_model_selection(harness, model)?;
    let selected = model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .ok_or_else(|| {
            "Company OS governed execution requires an exact selected model".to_owned()
        })?;
    // Company OS runs on the governed OMP runtime, so it shares OMP's ids.
    let canonical = if matches!(harness, HarnessId::Omp | HarnessId::CompanyOs) {
        canonical_omp_model(selected)
    } else {
        selected.to_owned()
    };
    if canonical == "default" {
        return Err(
            "Company OS governed execution refuses the ambiguous default model; select an exact model"
                .into(),
        );
    }
    Ok(canonical)
}

/// Validate the model-provider portion of a run without confusing a model
/// provider with a second ACP runtime. Pi and OMP may select provider-qualified
/// subscription models that their own catalogs advertise; the standalone
/// Codex harness may not receive one of those ids because that would make the
/// runtime composition ambiguous and unrecorded.
pub fn validate_model_selection(harness: HarnessId, model: Option<&str>) -> Result<(), String> {
    let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) else {
        return Ok(());
    };
    let provider = model
        .split_once('/')
        .map(|(provider, _)| provider.trim().to_ascii_lowercase());
    if !matches!(
        harness,
        HarnessId::Pi | HarnessId::Omp | HarnessId::CompanyOs
    ) && provider.as_deref() == Some(OMP_CODEX_PROVIDER)
    {
        return Err(format!(
            "{OMP_CODEX_PROVIDER} model selection is supported inside the Pi or OMP harness; select one of those harnesses instead of nesting a provider model in {harness:?}"
        ));
    }
    Ok(())
}

/// Return a stable error instead of allowing an unrepresented provider stack
/// to be inferred from UI state or an environment variable. In particular,
/// `Codex` cannot be silently nested inside the `OMP` harness and called a
/// governed Codex run: only a single provider may be admitted per run.
pub fn validate_nested_provider(outer: HarnessId, inner: HarnessId) -> Result<(), String> {
    let Some(outer_capability) = provider_capability(outer) else {
        return Err(format!("{outer:?} is not a composable provider runtime"));
    };
    let Some(inner_capability) = provider_capability(inner) else {
        return Err(format!("{inner:?} is not a composable provider runtime"));
    };
    if outer_capability.supports_nested_provider && inner_capability.supports_company_os {
        return Ok(());
    }
    Err(format!(
        "nested provider runtimes are unsupported: {inner:?} cannot run inside {outer:?}; select one provider as the governed runtime"
    ))
}

pub const fn provider_lane(
    id: HarnessId,
    _configured: HarnessExecutionLane,
) -> HarnessExecutionLane {
    if brokered_provider(id) {
        HarnessExecutionLane::CompanyOsBroker
    } else {
        HarnessExecutionLane::LocalDevelopment
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_provider_policy_never_selects_local_execution() {
        for requested in [
            None,
            Some("direct"),
            Some("local"),
            Some("development"),
            Some("dev"),
            Some("unknown"),
        ] {
            assert_eq!(
                lane_for_runtime_mode(requested),
                HarnessExecutionLane::CompanyOsBroker
            );
        }
        assert_eq!(
            provider_lane(HarnessId::ClaudeCode, HarnessExecutionLane::CompanyOsBroker),
            HarnessExecutionLane::CompanyOsBroker
        );
        assert_eq!(
            provider_lane(
                HarnessId::ClaudeCode,
                HarnessExecutionLane::LocalDevelopment
            ),
            HarnessExecutionLane::CompanyOsBroker
        );
        assert_eq!(
            provider_lane(HarnessId::Local, HarnessExecutionLane::CompanyOsBroker),
            HarnessExecutionLane::LocalDevelopment
        );
    }

    #[test]
    fn provider_slots_are_distinct_company_os_provider_slots() {
        for id in [HarnessId::Codex, HarnessId::Omp, HarnessId::OpenRouter] {
            let capability = provider_capability(id).expect("provider capability");
            assert!(capability.supports_company_os);
            assert!(!capability.supports_local_development);
            assert!(!capability.supports_nested_provider);
            assert_eq!(brokered_provider(id), true);
            assert!(broker_provider_name(id).is_some());
        }
    }

    #[test]
    fn codex_inside_omp_is_rejected_instead_of_implying_governance() {
        let error = validate_nested_provider(HarnessId::Omp, HarnessId::Codex)
            .expect_err("nested provider execution must not be implicit");
        assert!(error.contains("Codex"));
        assert!(error.contains("Omp"));
        assert!(validate_nested_provider(HarnessId::CompanyOs, HarnessId::Codex).is_err());
    }

    #[test]
    fn pi_and_omp_accept_a_codex_model_provider_but_standalone_codex_does_not() {
        assert!(validate_model_selection(HarnessId::Omp, Some("openai-codex/gpt-5.5")).is_ok());
        assert!(validate_model_selection(HarnessId::Pi, Some("openai-codex/gpt-5.5")).is_ok());
        assert!(validate_model_selection(HarnessId::Codex, Some("openai-codex/gpt-5.5")).is_err());
        assert_eq!(canonical_omp_model("gpt-5.5"), "openai-codex/gpt-5.5");
        assert_eq!(
            canonical_omp_model("openai-codex/gpt-5.5"),
            "openai-codex/gpt-5.5"
        );
    }

    #[test]
    fn governed_model_identity_is_exact_and_canonical() {
        assert_eq!(
            canonical_governed_model(HarnessId::Omp, Some("gpt-5.5")).unwrap(),
            "openai-codex/gpt-5.5"
        );
        assert!(canonical_governed_model(HarnessId::Omp, None).is_err());
        assert!(canonical_governed_model(HarnessId::Omp, Some("default")).is_err());
    }

    #[test]
    fn typed_readiness_rejects_identity_drift_and_preserves_reset_time() {
        let body = r#"{"schema":"hsm.company_os.provider_readiness.v1","harness":"omp","model":"openai-codex/gpt-5.4-mini","status":"quota_exhausted","message":"Codex subscription usage is exhausted","retryAt":"2026-08-23T03:48:54+00:00"}"#;
        let readiness = parse_provider_readiness(body, "omp", "openai-codex/gpt-5.4-mini")
            .expect("typed readiness");
        assert_eq!(
            unavailable_readiness_message(&readiness).as_deref(),
            Some("Codex subscription usage is exhausted until 2026-08-23T03:48:54+00:00")
        );
        assert!(parse_provider_readiness(body, "pi", "openai-codex/gpt-5.4-mini").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cold_provider_probe_can_finish_after_inner_usage_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temporary broker directory");
        let broker = temp.path().join(PROVIDER_BROKER_NAME);
        std::fs::write(
            &broker,
            r#"#!/bin/sh
sleep 16
printf '%s\n' '{"schema":"hsm.company_os.provider_readiness.v1","harness":"codex","model":"gpt-5.6-sol","status":"ready","message":"Codex subscription is ready","retryAt":null}'
"#,
        )
        .expect("write cold broker fixture");
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755))
            .expect("make cold broker executable");

        assert_eq!(
            probe_model_readiness(&broker, "codex", "gpt-5.6-sol").await,
            ModelReadiness::Ready
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_provider_probe_never_returns_backend_stderr() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temporary broker directory");
        let broker = temp.path().join(PROVIDER_BROKER_NAME);
        std::fs::write(
            &broker,
            "#!/bin/sh\nprintf '%s\\n' 'company-os-command-runner: command registry validation failed: [' >&2\nexit 70\n",
        )
        .expect("write failing broker fixture");
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755))
            .expect("make failing broker executable");

        assert_eq!(
            probe_model_readiness(&broker, "codex", "gpt-5.6-sol").await,
            ModelReadiness::Unknown {
                message: PROVIDER_READINESS_UNAVAILABLE_MESSAGE.into(),
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_model_scoped_quota_does_not_disable_other_model_families() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temporary broker directory");
        let broker = temp.path().join(PROVIDER_BROKER_NAME);
        std::fs::write(
            &broker,
            r#"#!/bin/sh
if [ "$1" = "--readiness-batch" ]; then
  printf '%s\n' '{"schema":"hsm.company_os.provider_readiness_batch.v1","harness":"claude-code","reports":[{"model":"claude-fable-5","status":"quota_exhausted","message":"Claude subscription usage is exhausted","retryAt":"2026-08-25T04:00:00+00:00"},{"model":"claude-opus-5","status":"ready","message":"Claude subscription is ready","retryAt":null}]}'
  exit 0
fi
model="$4"
seen="${0}.seen"
if [ -e "$seen" ]; then
  printf '{"schema":"hsm.company_os.provider_readiness.v1","harness":"claude-code","model":"%s","status":"unknown","message":"Additional usage probe was rate limited","retryAt":null}\n' "$model"
  exit 0
fi
: > "$seen"
if [ "$model" = "claude-fable-5" ]; then
  printf '{"schema":"hsm.company_os.provider_readiness.v1","harness":"claude-code","model":"%s","status":"quota_exhausted","message":"Claude subscription usage is exhausted","retryAt":"2026-08-25T04:00:00+00:00"}\n' "$model"
else
  printf '{"schema":"hsm.company_os.provider_readiness.v1","harness":"claude-code","model":"%s","status":"ready","message":"Claude subscription is ready","retryAt":null}\n' "$model"
fi
"#,
        )
        .expect("write fake broker");
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755))
            .expect("make fake broker executable");

        let models = vec![
            Model {
                id: "claude-fable-5".into(),
                label: "Fable 5".into(),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            },
            Model {
                id: "claude-opus-5".into(),
                label: "Opus 5".into(),
                description: None,
                reasoning_levels: Vec::new(),
                options: Vec::new(),
                readiness: Default::default(),
            },
        ];

        let decorated = decorate_model_readiness(&broker, "claude-code", models).await;

        assert!(matches!(
            decorated[0].readiness,
            ModelReadiness::QuotaExhausted { .. }
        ));
        assert_eq!(decorated[1].readiness, ModelReadiness::Ready);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_reuses_only_a_recent_ready_from_the_picker() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("temporary broker directory");
        let broker = temp.path().join(PROVIDER_BROKER_NAME);
        let calls = temp.path().join("calls");
        std::fs::write(
            &broker,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$1 $4" >> '{}'
if [ "$1" = "--readiness-batch" ]; then
  printf '%s\n' '{{"schema":"hsm.company_os.provider_readiness_batch.v1","harness":"claude-code","reports":[{{"model":"claude-fable-5","status":"quota_exhausted","message":"Claude subscription usage is exhausted","retryAt":null}},{{"model":"claude-opus-5","status":"ready","message":"Claude subscription is ready","retryAt":null}}]}}'
  exit 0
fi
printf '{{"schema":"hsm.company_os.provider_readiness.v1","harness":"claude-code","model":"%s","status":"quota_exhausted","message":"Claude subscription usage is exhausted","retryAt":null}}\n' "$4"
"#,
                calls.display()
            ),
        )
        .expect("write fake broker");
        std::fs::set_permissions(&broker, std::fs::Permissions::from_mode(0o755))
            .expect("make fake broker executable");
        let model = |id: &str| Model {
            id: id.into(),
            label: id.into(),
            description: None,
            reasoning_levels: Vec::new(),
            options: Vec::new(),
            readiness: Default::default(),
        };
        let picker_calls = || std::fs::read_to_string(&calls).unwrap_or_default();

        decorate_model_readiness(
            &broker,
            "claude-code",
            vec![model("claude-fable-5"), model("claude-opus-5")],
        )
        .await;
        let after_picker = picker_calls();

        assert_eq!(
            turn_model_readiness(&broker, "claude-code", "claude-opus-5").await,
            ModelReadiness::Ready
        );
        assert_eq!(
            picker_calls(),
            after_picker,
            "a recent ready must not be re-probed"
        );

        assert!(matches!(
            turn_model_readiness(&broker, "claude-code", "claude-fable-5").await,
            ModelReadiness::QuotaExhausted { .. }
        ));
        assert_eq!(
            picker_calls(),
            format!("{after_picker}--readiness claude-fable-5\n"),
            "anything but a recent ready is probed again before admission"
        );
    }
}
