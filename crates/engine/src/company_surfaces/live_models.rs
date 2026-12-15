//! Desktop availability is advisory. No provider observations are fabricated,
//! and a run must still be admitted for its exact model and provider.
use super::{CompanyFirstRunProjection, CompanyOsBinding};
use crate::registry::{HarnessRegistry, governed_harness_id};
use futures::{StreamExt, stream};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use zeron_harness::{HarnessExecutionLane, runtime_policy::brokered_provider};
use zeron_proto::{HarnessId, Model, ModelReadiness};

#[derive(Default)]
pub(super) struct LiveModels {
    pub registry: Option<Arc<HarnessRegistry>>,
    latest: Mutex<HashMap<HarnessId, Observation>>,
}

struct Observation {
    company: String,
    at: Instant,
    ready: bool,
}

pub(crate) fn active_company() -> Option<String> {
    CompanyOsBinding::from_environment()
        .ok()
        .map(|b| b.company_id)
}

impl LiveModels {
    // Both discovery paths use governed, live catalogs. Never pass static or
    // disk-backed rows here. Keep only the outcome, never account details.
    pub fn observe(&self, company: &str, id: HarnessId, models: &[Model]) -> bool {
        if !brokered_provider(id)
            || !governed_harness_id(id)
            || active_company().as_deref() != Some(company)
        {
            return false;
        }
        let ready = models
            .iter()
            .any(|m| !m.id.is_empty() && m.readiness == ModelReadiness::Ready);
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                Observation {
                    company: company.to_owned(),
                    at: Instant::now(),
                    ready,
                },
            );
        ready
    }

    fn cached(&self, company: &str, id: HarnessId) -> Option<bool> {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let entry = latest.get(&id)?;
        let ttl = Duration::from_secs(if entry.ready { 90 } else { 30 });
        (entry.company == company && entry.at.elapsed() < ttl).then_some(entry.ready)
    }

    pub async fn refresh(&self, projection: &mut CompanyFirstRunProjection, defer: bool) {
        let Some(registry) = self.registry.as_ref() else {
            return;
        };
        let Some(company) = projection.company_id.as_deref() else {
            return;
        };
        if projection.issue_code.as_deref() != Some("model_not_ready")
            || !projection.principal_active
            || projection.company_name.is_none()
        {
            return;
        }

        let enabled: Vec<_> = registry
            .enabled_set()
            .into_iter()
            .filter(|id| brokered_provider(*id) && governed_harness_id(*id))
            .collect();
        if !enabled
            .iter()
            .any(|&id| self.cached(company, id) == Some(true))
        {
            let missing = enabled
                .iter()
                .copied()
                .filter(|&id| self.cached(company, id).is_none())
                .collect::<Vec<_>>();
            if missing.is_empty() {
                return;
            }
            if defer {
                projection.issue_code = Some("model_checking".into());
                return;
            }

            let probes = stream::iter(missing)
                .map(|id| async move {
                    let Ok(harness) = registry.resolve_for_run(id) else {
                        return false;
                    };
                    if harness.execution_lane() != HarnessExecutionLane::CompanyOsBroker {
                        return false;
                    }
                    registry
                        .discover_models(id)
                        .await
                        .is_ok_and(|rows| self.observe(company, id, &rows))
                })
                .buffer_unordered(2);
            // Cold-start broker probes can take as long as the picker deadline.
            // Never cache a timeout as an unavailable account.
            if tokio::time::timeout(Duration::from_secs(90), probes.any(std::future::ready))
                .await
                .is_err()
            {
                projection.issue_code = Some("model_checking".into());
            }
        }
        if enabled
            .iter()
            .any(|&id| self.cached(company, id) == Some(true))
        {
            projection.model_ready = true;
            projection.issue_code = projection
                .proof_run_id
                .is_none()
                .then(|| "proof_not_ready".into());
        }
    }
}
