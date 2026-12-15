//! An A/B trial can use only concrete targets admitted by the local picker.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub harness: HarnessId,
    pub id: String,
    pub label: String,
}

impl Candidate {
    pub fn key(&self) -> String {
        format!("{:?}/{}", self.harness, self.id)
    }

    pub fn provider(&self) -> String {
        pool::catalog_key(self.harness, &self.id)
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    }
}

impl Pickers {
    pub(crate) fn comparison_choices(&self, cx: &App) -> Vec<Candidate> {
        if self.space_target(cx).is_some() || self.state.read(cx).selected_chat.is_some() {
            return Vec::new();
        }
        let mut options = Vec::new();
        let mut seen = HashSet::new();
        for desc in self.rail_descriptors(cx) {
            if !zeron_engine::registry::descriptor_run_available(&desc)
                || !self.has_live_catalog(desc.id)
            {
                continue;
            }
            let Some(models) = self.models.get(&desc.id).and_then(Loadable::ready) else {
                continue;
            };
            for m in models {
                if m.readiness != ModelReadiness::Ready
                    || m.id == "company-os-policy"
                    || zeron_harness::runtime_policy::canonical_governed_model(desc.id, Some(&m.id))
                        .as_deref()
                        != Ok(m.id.as_str())
                    || !seen.insert(pool::catalog_key(desc.id, &m.id))
                {
                    continue;
                }
                options.push(Candidate {
                    harness: desc.id,
                    id: m.id.clone(),
                    label: format!("{} · {}", desc.name, m.label),
                });
            }
        }
        options
    }

    pub(crate) fn apply_comparison(&mut self, model: &Candidate, cx: &mut Context<Self>) -> bool {
        if !self.comparison_choices(cx).contains(model) {
            return false;
        }
        self.pool_role = None;
        if self.effective_harness(cx) != Some(model.harness) {
            self.pick_harness(model.harness, cx);
        }
        self.pick_model(model.id.clone(), cx);
        cx.notify();
        true
    }
}
