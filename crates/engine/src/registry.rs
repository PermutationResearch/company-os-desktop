//! HarnessRegistry — the engine's harness catalog: eager instances (mock) plus
//! lazy Company OS broker adapters resolved on first use. Lazy slots carry a
//! static descriptor so `ListHarnesses` never forces a spawn.
//!
//! Also owns the device's harness ENABLEMENT (Settings → Agents): which harnesses
//! this device's composer offers, persisted in `{data_dir}/harness-prefs.json`.
//! Per-device because CLI installs are — a viewer retargets the settings page at
//! another device and edits THAT device's set over the forwarded RPCs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use zeron_harness::{Harness, HarnessError, mock::MockHarness};
use zeron_proto::{AgentEvent, DoneStatus, HarnessId, ReasoningLevel, SteeringMode};

/// What `ListHarnesses` reports per harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDescriptor {
    pub id: HarnessId,
    pub name: String,
    pub supports_steering: bool,
    pub steering_mode: SteeringMode,
    pub reasoning_levels: Vec<ReasoningLevel>,
    /// Whether the agent's CLI is present on the listing device (the settings
    /// enable-gate). Defaults true so catalogs from engines predating the
    /// field never read as uninstallable.
    #[serde(default = "default_installed")]
    pub installed: bool,
    /// Whether the listing device offers this harness (Settings → Agents).
    /// `None` — the catalog came from an engine predating the setting — means
    /// "unknown": consumers fall back to [`default_enabled`] membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

fn default_installed() -> bool {
    true
}

/// Company OS Desktop defaults to the governed Company OS boundary. Provider
/// and model choices are adapters within that boundary, never alternate
/// sources of business authority.
pub fn default_enabled() -> Vec<HarnessId> {
    vec![HarnessId::CompanyOs]
}

/// A descriptor's effective enabled flag ([`default_enabled`] membership when
/// the catalog predates the setting).
pub fn descriptor_enabled(descriptor: &HarnessDescriptor) -> bool {
    descriptor
        .enabled
        .unwrap_or_else(|| default_enabled().contains(&descriptor.id))
}

/// Production harness identities with a Company OS broker lane. OpenRouter is
/// a model provider inside OMP, not a separate harness.
pub fn governed_harness_id(id: HarnessId) -> bool {
    id == HarnessId::CompanyOs
        || (zeron_harness::runtime_policy::brokered_provider(id) && id != HarnessId::OpenRouter)
}

/// A device may offer a production run only when its installed adapter has a
/// Company OS broker lane and the device has enabled it. A persisted catalog
/// flag alone cannot turn an arbitrary ACP descriptor into a governed run.
pub fn descriptor_run_available(descriptor: &HarnessDescriptor) -> bool {
    descriptor.installed && descriptor_enabled(descriptor) && governed_harness_id(descriptor.id)
}

fn describe(harness: &dyn Harness) -> HarnessDescriptor {
    HarnessDescriptor {
        id: harness.id(),
        name: harness.display_name().to_string(),
        supports_steering: harness.supports_steering(),
        steering_mode: harness.steering_mode(),
        reasoning_levels: harness.reasoning_levels().to_vec(),
        installed: harness.installed(),
        enabled: None,
    }
}

fn provider_harness(id: HarnessId) -> Result<Arc<dyn Harness>, HarnessError> {
    zeron_harness::AcpHarness::governed(id)
        .map(|harness| Arc::new(harness) as Arc<dyn Harness>)
        .ok_or_else(|| HarnessError::Protocol(format!("{id:?} has no Company OS broker lane")))
}

fn provider_installed(id: HarnessId) -> bool {
    provider_harness(id)
        .map(|harness| harness.installed())
        .unwrap_or(false)
}

/// Steering support for a provider's static descriptor. Governed broker
/// sessions refuse persistent steering; the catalog must never imply that a
/// direct provider process is available from Company OS Desktop.
fn provider_supports_steering(id: HarnessId) -> bool {
    zeron_harness::runtime_policy::provider_lane(
        id,
        zeron_harness::runtime_policy::configured_lane(),
    ) == zeron_harness::HarnessExecutionLane::LocalDevelopment
}

/// The persisted shape of `harness-prefs.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HarnessPrefsFile {
    /// `None` = the user never touched the setting → the default set.
    enabled: Option<Vec<HarnessId>>,
}

type Factory = Box<dyn Fn() -> Result<Arc<dyn Harness>, HarnessError> + Send + Sync>;
type InstalledProbe = Box<dyn Fn() -> bool + Send + Sync>;

enum Slot {
    Ready(Arc<dyn Harness>),
    Lazy {
        descriptor: HarnessDescriptor,
        /// Re-run on every `descriptors()` call — a CLI installed mid-session
        /// shows up on the next settings/picker open, no restart needed.
        installed: InstalledProbe,
        factory: Factory,
    },
}

pub struct HarnessRegistry {
    slots: Mutex<HashMap<HarnessId, Slot>>,
    order: Mutex<Vec<HarnessId>>,
    /// This device's enabled set; `None` inner value = the default set.
    prefs: Mutex<HarnessPrefsFile>,
    /// Production registries offer every installed harness on first launch;
    /// bare test registries retain the governed-only default.
    auto_enable_installed: bool,
    /// Where the prefs persist; `None` (tests, bare registries) skips writes.
    prefs_path: Mutex<Option<PathBuf>>,
}

impl Default for HarnessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl HarnessRegistry {
    pub fn new() -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            prefs: Mutex::new(HarnessPrefsFile::default()),
            auto_enable_installed: false,
            prefs_path: Mutex::new(None),
        }
    }

    fn slots(&self) -> MutexGuard<'_, HashMap<HarnessId, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn order(&self) -> MutexGuard<'_, Vec<HarnessId>> {
        self.order.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn prefs(&self) -> MutexGuard<'_, HarnessPrefsFile> {
        self.prefs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Load `harness-prefs.json` from the engine data dir and remember the
    /// path for writes. Corrupt/missing files fall back to the default set.
    pub fn load_prefs(&self, data_dir: &Path) {
        let path = data_dir.join("harness-prefs.json");
        let loaded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<HarnessPrefsFile>(&text).ok())
            .unwrap_or_default();
        *self.prefs() = loaded;
        *self
            .prefs_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(path);
    }

    /// The enabled set in effect (the default set until the user edits it).
    pub fn enabled_set(&self) -> Vec<HarnessId> {
        let explicit = self.prefs().enabled.clone();
        let mut enabled = explicit.clone().unwrap_or_else(default_enabled);
        if explicit.is_none() {
            // The production picker should not require a second settings trip
            // before an installed Claude/Codex/OMP/compatible runtime can be
            // selected. Once Settings → Agents is edited, the persisted set is
            // authoritative (including an explicit disable).
            let candidates = if self.auto_enable_installed {
                self.order().clone()
            } else {
                vec![HarnessId::OpenRouter, HarnessId::Local]
            };
            for id in candidates {
                if id != HarnessId::Mock && self.installed_for(id) && !enabled.contains(&id) {
                    enabled.push(id);
                }
            }
        }
        enabled
    }

    /// Whether this device's CLI probe passes for `id` (no spawn, no resolve).
    fn installed_for(&self, id: HarnessId) -> bool {
        match self.slots().get(&id) {
            Some(Slot::Ready(harness)) => harness.installed(),
            Some(Slot::Lazy { installed, .. }) => installed(),
            None => false,
        }
    }

    /// Flip one harness's enablement and persist. Refuses unknown harnesses,
    /// enabling one whose CLI is missing (the settings gate, enforced where
    /// the state lives), and disabling the last enabled harness.
    pub fn set_enabled(&self, id: HarnessId, on: bool) -> Result<(), String> {
        if !self.slots().contains_key(&id) {
            return Err(format!("unknown harness {id:?}"));
        }
        if on && !self.installed_for(id) {
            return Err(format!("{id:?} CLI is not installed on this device"));
        }
        let mut set = self.enabled_set();
        match (on, set.contains(&id)) {
            (true, false) => set.push(id),
            (false, true) => {
                if set.len() == 1 {
                    return Err("cannot disable the last enabled harness".into());
                }
                set.retain(|h| *h != id);
            }
            _ => return Ok(()),
        }
        self.prefs().enabled = Some(set);
        self.persist_prefs();
        Ok(())
    }

    /// Best-effort atomic write (temp + rename, the ui-settings pattern).
    fn persist_prefs(&self) {
        let Some(path) = self
            .prefs_path
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let json = match serde_json::to_string_pretty(&*self.prefs()) {
            Ok(json) => json,
            Err(err) => {
                tracing::warn!(error = %err, "harness-prefs serialize failed");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(err) = std::fs::write(&tmp, json).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(error = %err, "harness-prefs save failed");
        }
    }

    pub fn register(&self, harness: Arc<dyn Harness>) {
        let id = harness.id();
        if self.slots().insert(id, Slot::Ready(harness)).is_none() {
            self.order().push(id);
        }
    }

    /// Register a slot resolved on first `resolve` (the factory result is
    /// cached). `installed` is the CLI-presence probe run per `descriptors()`
    /// call; it must never spawn.
    pub fn register_lazy(
        &self,
        descriptor: HarnessDescriptor,
        installed: InstalledProbe,
        factory: Factory,
    ) {
        let id = descriptor.id;
        if self
            .slots()
            .insert(
                id,
                Slot::Lazy {
                    descriptor,
                    installed,
                    factory,
                },
            )
            .is_none()
        {
            self.order().push(id);
        }
    }

    pub fn resolve(&self, id: HarnessId) -> Result<Arc<dyn Harness>, HarnessError> {
        let mut slots = self.slots();
        match slots.get(&id) {
            Some(Slot::Ready(harness)) => Ok(harness.clone()),
            Some(Slot::Lazy { factory, .. }) => {
                let harness = factory()?;
                slots.insert(id, Slot::Ready(harness.clone()));
                Ok(harness)
            }
            None => Err(HarnessError::NotInstalled(format!("{id:?}"))),
        }
    }

    /// The production dispatch gate. Catalog and enablement are checked again
    /// on the host, so a stale UI or a hand-crafted Run command cannot start a
    /// disabled, missing, or unbrokered harness.
    pub fn resolve_for_run(&self, id: HarnessId) -> Result<Arc<dyn Harness>, HarnessError> {
        if self.auto_enable_installed {
            let available = self
                .descriptors()
                .iter()
                .any(|descriptor| descriptor.id == id && descriptor_run_available(descriptor));
            let dev_mock = id == HarnessId::Mock
                && std::env::var("COMPANY_OS_DESKTOP_HARNESS")
                    .or_else(|_| std::env::var("ZERON_HARNESS"))
                    .ok()
                    .as_deref()
                    .map(str::trim)
                    == Some("mock");
            if !available && !dev_mock {
                return Err(HarnessError::Protocol(format!(
                    "{id:?} is not an installed, enabled Company OS harness on this device"
                )));
            }
        }
        self.resolve(id)
    }

    /// Catalog for `ListHarnesses` — never forces a lazy resolve.
    pub fn descriptors(&self) -> Vec<HarnessDescriptor> {
        let enabled = self.enabled_set();
        let slots = self.slots();
        self.order()
            .iter()
            .filter_map(|id| {
                let mut descriptor = match slots.get(id) {
                    Some(Slot::Ready(harness)) => describe(harness.as_ref()),
                    Some(Slot::Lazy {
                        descriptor,
                        installed,
                        ..
                    }) => HarnessDescriptor {
                        installed: installed(),
                        ..descriptor.clone()
                    },
                    None => return None,
                };
                descriptor.enabled = Some(enabled.contains(id));
                Some(descriptor)
            })
            .collect()
    }
}

/// The production registry: MockHarness (hidden from production pickers) plus
/// only Company OS and broker-admitted provider adapters.
pub fn default_registry() -> HarnessRegistry {
    // Warm the login-shell PATH snapshot in the background so the first
    // claude/codex resolve doesn't pay the shell-startup latency inline.
    zeron_harness::shell_env::prewarm();
    let mut registry = HarnessRegistry::new();
    // Offer installed runtimes in the picker immediately. Company OS remains
    // the default harness; this only removes the surprising extra opt-in for
    // harnesses already present on the device.
    registry.auto_enable_installed = true;
    registry.register(Arc::new(MockHarness {
        script: vec![
            AgentEvent::TextDelta {
                text: "## Streaming pipeline\n\nEvery turn flows through the same path:\n\n".into(),
            },
            AgentEvent::TextDelta {
                text: "1. **Doc command** — the composer queues a durable `run` entry\n2. **Host executor** — the chat's host device marks it processed, then dispatches\n3. **Fold** — events fold into parts and diff into the Loro doc every 120ms\n\n".into(),
            },
            AgentEvent::ToolCall {
                id: "mock-tool-1".into(),
                call: zeron_proto::ToolCall::Exec {
                    command: "cargo test --workspace".into(),
                },
            },
            AgentEvent::ToolResult {
                id: "mock-tool-1".into(),
                is_error: false,
                output: None,
                diff: None,
            },
            AgentEvent::ToolCall {
                id: "mock-tool-2".into(),
                call: zeron_proto::ToolCall::Exec {
                    command: "git log -5 --oneline --decorate && git merge-base HEAD origin/main"
                        .into(),
                },
            },
            AgentEvent::ToolResult {
                id: "mock-tool-2".into(),
                is_error: false,
                output: None,
                diff: None,
            },
            AgentEvent::TextDelta {
                text: "The `SegmentWriter` appends into `LoroText` so the oplog stays RLE-merged:\n\n```rust\nfolded = fold_event_into_parts(&folded, &event);\nwriter.sync(&folded)?; // 120ms coalesced commits\n```\n\nSynced to every device through the session room. *Mock harness reporting in.*".into(),
            },
            AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
                error_class: None,
            },
        ],
    }));
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::CompanyOs,
            name: "Company OS".into(),
            supports_steering: false,
            steering_mode: SteeringMode::TurnBoundary,
            reasoning_levels: Vec::new(),
            installed: true,
            enabled: None,
        },
        Box::new(|| zeron_harness::AcpHarness::company_os().installed()),
        Box::new(|| Ok(Arc::new(zeron_harness::AcpHarness::company_os()) as Arc<dyn Harness>)),
    );
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::ClaudeCode,
            name: "Claude Code".into(),
            supports_steering: provider_supports_steering(HarnessId::ClaudeCode),
            steering_mode: SteeringMode::StepBoundary,
            // Must mirror AcpHarness::claude()'s spec exactly — the
            // descriptor-stability rule (see the codex test below).
            reasoning_levels: vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
            ],
            installed: true,
            enabled: None,
        },
        Box::new(|| provider_installed(HarnessId::ClaudeCode)),
        Box::new(|| provider_harness(HarnessId::ClaudeCode)),
    );
    // Codex, same lazy pattern: the static descriptor mirrors AcpHarness::codex()
    // exactly (`describe()` after the first resolve must not change the
    // catalog entry) — "Codex" per the original HARNESS_LABEL, StepBoundary
    // steering via native `turn/steer`, and the unified reasoning ladder from
    // zeron_harness::codex::catalog. CLI discovery only happens when a
    // run/model call actually resolves the slot.
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::Codex,
            name: "Codex".into(),
            supports_steering: provider_supports_steering(HarnessId::Codex),
            steering_mode: SteeringMode::StepBoundary,
            reasoning_levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
                ReasoningLevel::Ultra,
            ],
            installed: true,
            enabled: None,
        },
        Box::new(|| provider_installed(HarnessId::Codex)),
        Box::new(|| provider_harness(HarnessId::Codex)),
    );
    // pi over ACP (community `pi-acp` adapter), same lazy pattern: the static
    // descriptor mirrors AcpHarness::pi() exactly — turn-boundary steering,
    // pi's thinking ladder minus its "off" tier.
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::Pi,
            name: "Pi".into(),
            supports_steering: provider_supports_steering(HarnessId::Pi),
            steering_mode: SteeringMode::TurnBoundary,
            reasoning_levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
            ],
            installed: true,
            enabled: None,
        },
        Box::new(|| provider_installed(HarnessId::Pi)),
        Box::new(|| provider_harness(HarnessId::Pi)),
    );
    // Oh My Pi ships its own native ACP server (`omp acp`). It remains a
    // distinct adapter choice, but every run is admitted by Company OS through
    // the provider broker.
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::Omp,
            name: "Oh My Pi".into(),
            supports_steering: provider_supports_steering(HarnessId::Omp),
            steering_mode: SteeringMode::TurnBoundary,
            reasoning_levels: vec![
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max,
            ],
            installed: true,
            enabled: None,
        },
        Box::new(|| provider_installed(HarnessId::Omp)),
        Box::new(|| provider_harness(HarnessId::Omp)),
    );
    registry.register_lazy(
        HarnessDescriptor {
            id: HarnessId::OpenRouter,
            name: "OpenRouter".into(),
            supports_steering: provider_supports_steering(HarnessId::OpenRouter),
            steering_mode: SteeringMode::TurnBoundary,
            reasoning_levels: Vec::new(),
            installed: false,
            enabled: None,
        },
        Box::new(|| provider_installed(HarnessId::OpenRouter)),
        Box::new(|| provider_harness(HarnessId::OpenRouter)),
    );
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_slot_lists_without_resolving() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let registry = HarnessRegistry::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        registry.register_lazy(
            HarnessDescriptor {
                id: HarnessId::Mock,
                name: "Lazy Mock".into(),
                supports_steering: true,
                steering_mode: SteeringMode::StepBoundary,
                reasoning_levels: vec![],
                installed: true,
                enabled: None,
            },
            Box::new(|| false),
            Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                Err(HarnessError::NotInstalled("nope".into()))
            }),
        );
        let listed = registry.descriptors();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Lazy Mock");
        // The listing runs the probe, not the stored placeholder.
        assert!(!listed[0].installed);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "listing must not force a resolve"
        );
        assert!(registry.resolve(HarnessId::Mock).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn default_registry_lists_company_os_and_optional_agent_slots() {
        let registry = default_registry();
        let ids: Vec<HarnessId> = registry.descriptors().iter().map(|d| d.id).collect();
        assert_eq!(
            ids,
            vec![
                HarnessId::Mock,
                HarnessId::CompanyOs,
                HarnessId::ClaudeCode,
                HarnessId::Codex,
                HarnessId::Pi,
                HarnessId::Omp,
                HarnessId::OpenRouter,
            ]
        );
        assert!(registry.resolve(HarnessId::Mock).is_ok());
        let company_os = registry.resolve(HarnessId::CompanyOs).unwrap();
        assert_eq!(company_os.display_name(), "Company OS");
        assert_eq!(company_os.steering_mode(), SteeringMode::TurnBoundary);
        assert!(registry.resolve(HarnessId::ClaudeCode).is_ok());
        // A codex-configured chat resolves the right harness (construction is
        // cheap; CLI discovery is deferred to models()/run()).
        let codex = registry.resolve(HarnessId::Codex).unwrap();
        assert_eq!(codex.id(), HarnessId::Codex);
        let pi = registry.resolve(HarnessId::Pi).unwrap();
        assert_eq!(pi.id(), HarnessId::Pi);
        assert_eq!(pi.display_name(), "Pi");
        assert_eq!(pi.steering_mode(), SteeringMode::TurnBoundary);
        assert_eq!(
            pi.reasoning_levels(),
            &[
                ReasoningLevel::Minimal,
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
                ReasoningLevel::Max
            ]
        );
        let omp = registry.resolve(HarnessId::Omp).unwrap();
        assert_eq!(omp.id(), HarnessId::Omp);
        assert_eq!(omp.display_name(), "Oh My Pi");
        assert_eq!(omp.steering_mode(), SteeringMode::TurnBoundary);
        assert_eq!(omp.reasoning_levels(), pi.reasoning_levels());
        let _ = registry.resolve(HarnessId::OpenRouter);
    }

    #[test]
    fn production_registry_offers_installed_harnesses_without_settings_opt_in() {
        let registry = default_registry();
        for descriptor in registry.descriptors() {
            if descriptor.id == HarnessId::Mock {
                continue;
            }
            if descriptor.installed || descriptor.id == HarnessId::CompanyOs {
                assert_eq!(
                    descriptor.enabled,
                    Some(true),
                    "installed harness {:?} should be picker-available",
                    descriptor.id
                );
            } else {
                assert_eq!(descriptor.enabled, Some(false));
            }
        }
    }

    #[test]
    fn production_run_resolution_checks_enablement_and_broker_identity() {
        let mut registry = HarnessRegistry::new();
        registry.auto_enable_installed = true;
        for id in [
            HarnessId::CompanyOs,
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::Grok,
            HarnessId::Hermes,
            HarnessId::OpenRouter,
        ] {
            test_slot(&registry, id, true);
        }
        registry.prefs().enabled = Some(vec![
            HarnessId::CompanyOs,
            HarnessId::ClaudeCode,
            HarnessId::Grok,
            HarnessId::Hermes,
            HarnessId::OpenRouter,
        ]);

        assert!(matches!(
            registry.resolve_for_run(HarnessId::Codex),
            Err(HarnessError::Protocol(_))
        ));
        for id in [HarnessId::Grok, HarnessId::Hermes, HarnessId::OpenRouter] {
            assert!(matches!(
                registry.resolve_for_run(id),
                Err(HarnessError::Protocol(_))
            ));
        }
        // An enabled brokered adapter passes this gate and reaches its
        // factory; this fixture's factory deliberately reports NotInstalled.
        assert!(matches!(
            registry.resolve_for_run(HarnessId::ClaudeCode),
            Err(HarnessError::NotInstalled(_))
        ));
    }

    #[test]
    fn default_registry_resolves_brokered_provider_slots_through_company_os() {
        let registry = default_registry();
        for id in registry
            .descriptors()
            .into_iter()
            .map(|descriptor| descriptor.id)
            .filter(|id| *id != HarnessId::Mock)
        {
            let harness = registry.resolve(id).expect("provider slot resolves");
            assert_eq!(
                harness.execution_lane(),
                zeron_harness::HarnessExecutionLane::CompanyOsBroker,
                "every production adapter, including {id:?}, must use Company OS authority"
            );
        }
    }

    #[test]
    fn codex_and_omp_are_independent_governed_picker_choices() {
        let registry = default_registry();
        let descriptors = registry.descriptors();
        for id in [HarnessId::Codex, HarnessId::Omp] {
            assert!(
                descriptors.iter().any(|descriptor| descriptor.id == id),
                "{id:?} must remain its own picker choice"
            );
            let harness = registry.resolve(id).expect("provider slot resolves");
            assert_eq!(
                harness.execution_lane(),
                zeron_harness::HarnessExecutionLane::CompanyOsBroker,
                "{id:?} must not silently fall back to a direct provider"
            );
        }
    }

    /// Catalogs serialized by engines that predate the `installed`/`enabled`
    /// fields must keep deserializing — installed, and enabled per the
    /// default-set fallback (Company OS yes, direct agents no).
    #[test]
    fn descriptor_without_new_fields_parses_with_fallbacks() {
        let parse = |id: &str| -> HarnessDescriptor {
            serde_json::from_str(&format!(
                r#"{{
                    "id": "{id}",
                    "name": "x",
                    "supportsSteering": true,
                    "steeringMode": "step-boundary",
                    "reasoningLevels": []
                }}"#
            ))
            .unwrap()
        };
        let company_os = parse("company-os");
        assert!(company_os.installed);
        assert_eq!(company_os.enabled, None);
        assert!(descriptor_enabled(&company_os));
        assert!(!descriptor_enabled(&parse("claude-code")));
        assert!(!descriptor_enabled(&parse("grok")));
    }

    /// A registry slot for the tests below: installed probe fixed, factory
    /// never expected to run.
    fn test_slot(registry: &HarnessRegistry, id: HarnessId, installed: bool) {
        registry.register_lazy(
            HarnessDescriptor {
                id,
                name: format!("{id:?}"),
                supports_steering: true,
                steering_mode: SteeringMode::StepBoundary,
                reasoning_levels: vec![],
                installed: true,
                enabled: None,
            },
            Box::new(move || installed),
            Box::new(|| Err(HarnessError::NotInstalled("test slot".into()))),
        );
    }

    /// `descriptors()` stamps the per-device enabled flag; `set_enabled`
    /// guards the gate (no enabling missing CLIs, no disabling the last one)
    /// and persists across a reload.
    #[test]
    fn enablement_stamps_guards_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let registry = HarnessRegistry::new();
        registry.load_prefs(dir.path());
        test_slot(&registry, HarnessId::CompanyOs, true);
        test_slot(&registry, HarnessId::ClaudeCode, true);
        test_slot(&registry, HarnessId::Codex, true);
        test_slot(&registry, HarnessId::Grok, true);
        test_slot(&registry, HarnessId::Hermes, false);

        // Default set stamped: only the governed Company OS boundary is on.
        let flags: Vec<(HarnessId, Option<bool>)> = registry
            .descriptors()
            .into_iter()
            .map(|d| (d.id, d.enabled))
            .collect();
        assert_eq!(
            flags,
            vec![
                (HarnessId::CompanyOs, Some(true)),
                (HarnessId::ClaudeCode, Some(false)),
                (HarnessId::Codex, Some(false)),
                (HarnessId::Grok, Some(false)),
                (HarnessId::Hermes, Some(false)),
            ]
        );

        // The gate: a missing CLI can't be enabled; unknown ids refuse.
        assert!(registry.set_enabled(HarnessId::Hermes, true).is_err());
        assert!(registry.set_enabled(HarnessId::Pi, true).is_err());
        // Installed CLIs toggle both ways; no-op flips are fine.
        registry.set_enabled(HarnessId::Grok, true).unwrap();
        registry.set_enabled(HarnessId::Grok, true).unwrap();
        registry.set_enabled(HarnessId::CompanyOs, false).unwrap();
        // Grok is the last one standing — refusing keeps the composer usable.
        assert!(registry.set_enabled(HarnessId::Grok, false).is_err());
        assert_eq!(registry.enabled_set(), vec![HarnessId::Grok]);

        // A fresh registry over the same data dir reads the persisted set.
        let reloaded = HarnessRegistry::new();
        reloaded.load_prefs(dir.path());
        assert_eq!(reloaded.enabled_set(), vec![HarnessId::Grok]);
    }

    /// The Codex lazy descriptor must be indistinguishable from `describe()`
    /// after the first resolve — otherwise the catalog entry silently changes
    /// the moment the harness is used (name/ladder flip in the picker rail).
    /// (KNOWN GAP, predates this slot: the claude-code descriptor advertises
    /// `[Ultrathink]` while the resolved adapter reports `[Low..Max]` — left
    /// as-is here; flagged for its own pass.)
    #[test]
    fn codex_lazy_descriptor_matches_resolved_harness() {
        let registry = default_registry();
        let before = registry
            .descriptors()
            .into_iter()
            .find(|d| d.id == HarnessId::Codex)
            .unwrap();
        registry.resolve(HarnessId::Codex).unwrap();
        let after = registry
            .descriptors()
            .into_iter()
            .find(|d| d.id == HarnessId::Codex)
            .unwrap();
        assert_eq!(before.name, after.name);
        assert_eq!(before.supports_steering, after.supports_steering);
        assert_eq!(before.steering_mode, after.steering_mode);
        assert_eq!(before.reasoning_levels, after.reasoning_levels);
    }
}
