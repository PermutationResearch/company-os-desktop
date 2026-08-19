//! Selection policy for provider runtimes.
//!
//! Provider names are a presentation choice; the execution lane is the trust
//! decision. Company OS is the default. A direct CLI is available only when a
//! user explicitly selects the local/development lane.

use zeron_proto::HarnessId;

use crate::HarnessExecutionLane;

pub const RUNTIME_MODE_ENV: &str = "COMPANY_OS_DESKTOP_RUNTIME";
pub const PROVIDER_BROKER_EXECUTABLE_ENV: &str = "COMPANY_OS_PROVIDER_BROKER_EXECUTABLE";
pub const PROVIDER_BROKER_NAME: &str = "company-os-provider-broker";
/// OMP's provider id for ChatGPT/Codex-backed models. This is a model
/// provider selection inside the OMP agent loop, not the separate Codex ACP
/// runtime represented by [`HarnessId::Codex`].
pub const OMP_CODEX_PROVIDER: &str = "openai-codex";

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
        supports_local_development: true,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Codex,
        broker_name: "codex",
        supports_company_os: true,
        supports_local_development: true,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Pi,
        broker_name: "pi",
        supports_company_os: true,
        supports_local_development: true,
        supports_nested_provider: false,
    },
    ProviderCapability {
        provider: HarnessId::Omp,
        broker_name: "omp",
        supports_company_os: true,
        supports_local_development: true,
        supports_nested_provider: false,
    },
];

/// Resolve the desktop's execution lane. Unknown values fail closed to the
/// governed lane rather than creating a new implicit bypass spelling.
pub fn configured_lane() -> HarnessExecutionLane {
    match std::env::var(RUNTIME_MODE_ENV)
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("direct" | "local" | "development" | "dev") => HarnessExecutionLane::LocalDevelopment,
        _ => HarnessExecutionLane::CompanyOsBroker,
    }
}

/// The ACP provider slots that must cross the Company OS broker in the
/// governed lane. OpenRouter/local are separate text-only adapters and remain
/// explicitly local by design.
pub const fn brokered_provider(id: HarnessId) -> bool {
    match id {
        HarnessId::ClaudeCode | HarnessId::Codex | HarnessId::Pi | HarnessId::Omp => true,
        _ => false,
    }
}

pub const fn broker_provider_name(id: HarnessId) -> Option<&'static str> {
    match id {
        HarnessId::ClaudeCode => Some("claude-code"),
        HarnessId::Codex => Some("codex"),
        HarnessId::Pi => Some("pi"),
        HarnessId::Omp => Some("omp"),
        _ => None,
    }
}

pub const fn provider_capability(id: HarnessId) -> Option<ProviderCapability> {
    match id {
        HarnessId::ClaudeCode => Some(PROVIDER_CAPABILITIES[0]),
        HarnessId::Codex => Some(PROVIDER_CAPABILITIES[1]),
        HarnessId::Pi => Some(PROVIDER_CAPABILITIES[2]),
        HarnessId::Omp => Some(PROVIDER_CAPABILITIES[3]),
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

/// Validate the model-provider portion of a run without confusing a model
/// provider with a second ACP runtime. OMP may select any provider-qualified
/// model that its own catalog advertises; the standalone Codex harness may
/// not receive an OMP Codex model id because that would make the runtime
/// composition ambiguous and unrecorded.
pub fn validate_model_selection(harness: HarnessId, model: Option<&str>) -> Result<(), String> {
    let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) else {
        return Ok(());
    };
    let provider = model
        .split_once('/')
        .map(|(provider, _)| provider.trim().to_ascii_lowercase());
    if harness != HarnessId::Omp && provider.as_deref() == Some(OMP_CODEX_PROVIDER) {
        return Err(format!(
            "{OMP_CODEX_PROVIDER} model selection is supported inside the OMP harness; select OMP instead of nesting a provider model in {harness:?}"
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
    configured: HarnessExecutionLane,
) -> HarnessExecutionLane {
    if brokered_provider(id) && matches!(configured, HarnessExecutionLane::CompanyOsBroker) {
        HarnessExecutionLane::CompanyOsBroker
    } else {
        HarnessExecutionLane::LocalDevelopment
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_explicit_direct_mode_selects_local_provider_execution() {
        assert_eq!(
            provider_lane(HarnessId::ClaudeCode, HarnessExecutionLane::CompanyOsBroker),
            HarnessExecutionLane::CompanyOsBroker
        );
        assert_eq!(
            provider_lane(
                HarnessId::ClaudeCode,
                HarnessExecutionLane::LocalDevelopment
            ),
            HarnessExecutionLane::LocalDevelopment
        );
        assert_eq!(
            provider_lane(HarnessId::Local, HarnessExecutionLane::CompanyOsBroker),
            HarnessExecutionLane::LocalDevelopment
        );
    }

    #[test]
    fn codex_and_omp_are_distinct_company_os_provider_slots() {
        for id in [HarnessId::Codex, HarnessId::Omp] {
            let capability = provider_capability(id).expect("provider capability");
            assert!(capability.supports_company_os);
            assert!(capability.supports_local_development);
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
    fn omp_accepts_a_codex_model_provider_but_standalone_codex_does_not() {
        assert!(validate_model_selection(HarnessId::Omp, Some("openai-codex/gpt-5.5")).is_ok());
        assert!(validate_model_selection(HarnessId::Codex, Some("openai-codex/gpt-5.5")).is_err());
        assert_eq!(canonical_omp_model("gpt-5.5"), "openai-codex/gpt-5.5");
        assert_eq!(
            canonical_omp_model("openai-codex/gpt-5.5"),
            "openai-codex/gpt-5.5"
        );
    }
}
