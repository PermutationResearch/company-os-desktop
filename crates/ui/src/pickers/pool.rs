//! The host confirms the eligible models. Comparison data can rank them,
//! but can never introduce a provider, grant access or execute a request.
use super::{
    pool_score::{Metrics, Role},
    *,
};
use std::sync::LazyLock;

static ESTIMATES: LazyLock<HashMap<String, Metrics>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("metrics.json")).expect("bundled model estimates")
});

pub(super) fn catalog_key(harness: HarnessId, id: &str) -> String {
    match harness {
        HarnessId::Codex => format!("openai-codex/{id}"),
        HarnessId::ClaudeCode => format!("anthropic/{id}"),
        HarnessId::OpenRouter => format!(
            "openrouter/{}",
            id.strip_prefix("openrouter/").unwrap_or(id)
        ),
        _ => id.to_owned(),
    }
}

pub(super) fn metrics(harness: HarnessId, id: &str) -> Metrics {
    let key = catalog_key(harness, id);
    ESTIMATES.get(&key).copied().unwrap_or_default()
}

pub(super) fn comparison(harness: HarnessId, id: &str) -> String {
    let data = metrics(harness, id);
    let mut labels = Vec::new();
    if let Some(score) = data.int {
        labels.push(format!("Int {score:.0}"));
    }
    if let Some(rate) = data.tps {
        labels.push(format!("{rate:.0} t/s"));
    }
    if let Some(price) = data.price {
        labels.push(format!("$\u{2009}{price:.3}/M"));
    }
    labels.join(" · ")
}

fn ready_equivalent<'a>(company: &'a [Model], harness: HarnessId, id: &str) -> Option<&'a Model> {
    let key = catalog_key(harness, id);
    company
        .iter()
        .find(|m| m.id == key && matches!(m.readiness, ModelReadiness::Ready))
}

impl Pickers {
    // Company OS uses the OMP adapter under the broker. Only use its own
    // host-confirmed catalog, never a preview or the standalone OMP slot.
    fn company_models(&self) -> &[Model] {
        if !self.has_live_catalog(HarnessId::CompanyOs)
            || !self.harnesses.ready().is_some_and(|list| {
                list.iter().any(|d| {
                    d.id == HarnessId::CompanyOs
                        && zeron_engine::registry::descriptor_run_available(d)
                })
            })
        {
            return &[];
        }
        self.models
            .get(&HarnessId::CompanyOs)
            .and_then(Loadable::ready)
            .map_or(&[], Vec::as_slice)
    }

    // Existing chats and explicit draft models are handled by effective_model_id.
    // For an unpinned company draft, reuse the operator's last Codex model
    // through OMP. A usable company policy or a concrete saved pin wins.
    pub(super) fn company_draft_model<'a>(&'a self, saved: Option<&'a str>) -> Option<&'a str> {
        let models = self.company_models();
        let mut fallback = saved;
        if let Some(id) = saved {
            let Some(policy) =
                zeron_harness::runtime_policy::migrate_legacy_model(HarnessId::CompanyOs, Some(id))
            else {
                return saved;
            };
            let Some(row) = models.iter().find(|m| m.id == policy) else {
                return saved;
            };
            if row.readiness.selectable() {
                return Some(&row.id);
            }
            fallback = Some(&row.id);
        }
        self.defaults
            .model_for(HarnessId::Codex)
            .and_then(|last| ready_equivalent(models, HarnessId::Codex, &last.id))
            .map(|model| model.id.as_str())
            .or(fallback)
    }

    fn pool_candidates(&self, cx: &App) -> Vec<(HarnessId, &Model)> {
        let mut rows = Vec::new();
        let company = self.company_models();
        for descriptor in self.rail_descriptors(cx) {
            let id = descriptor.id;
            if !self.has_live_catalog(id) {
                continue;
            }
            let Some(models) = self.models.get(&id).and_then(Loadable::ready) else {
                continue;
            };
            // Keep the same subscription and model. No API-key candidates,
            // cross-provider substitutions, or changes to starred routes.
            if self.defaults.favorites.is_empty()
                && matches!(id, HarnessId::Codex | HarnessId::ClaudeCode)
            {
                rows.extend(
                    models
                        .iter()
                        .filter(|model| matches!(model.readiness, ModelReadiness::Ready))
                        .map(|model| {
                            ready_equivalent(company, id, &model.id)
                                .map_or((id, model), |m| (HarnessId::CompanyOs, m))
                        }),
                );
            }
            for star in self.defaults.favorites.iter().filter(|f| f.harness == id) {
                if let Some(m) = models
                    .iter()
                    .find(|m| m.id == star.model && m.readiness.selectable())
                {
                    rows.push((id, m));
                }
            }
        }
        rows
    }

    // Selecting a role and subsequent catalog changes both take the ordinary
    // chat-config path. The engine still admits exactly one concrete model.
    pub(super) fn route_pool(&mut self, role: Role, cx: &mut Context<Self>) {
        if self.title.is_some() || self.harness_locked(cx) {
            return;
        }
        let winner = self
            .pool_candidates(cx)
            .into_iter()
            .max_by(|(a, x), (b, y)| {
                matches!(x.readiness, ModelReadiness::Ready)
                    .cmp(&matches!(y.readiness, ModelReadiness::Ready))
                    .then_with(|| {
                        metrics(*a, &x.id)
                            .score(role)
                            .total_cmp(&metrics(*b, &y.id).score(role))
                    })
                    .then_with(|| y.id.cmp(&x.id))
            })
            .map(|(id, m)| (id, m.id.clone()));
        if let Some((harness, model)) = winner {
            if self.effective_harness(cx) != Some(harness) {
                self.pick_harness(harness, cx);
            }
            if self.effective_model_id(cx) != Some(&model)
                || self
                    .state
                    .read(cx)
                    .selected_chat_row()
                    .and_then(|row| row.config.as_ref())
                    .is_some_and(|config| config.harness != harness)
            {
                self.pick_model(model, cx);
            }
        }
        self.pool_role = Some(role);
        self.active = self.selected_model_index(cx);
        cx.notify();
    }

    pub(super) fn refresh_pool(&mut self, cx: &mut Context<Self>) {
        if let Some(role) = self.pool_role {
            self.route_pool(role, cx);
        }
    }

    pub(super) fn pool_unavailable(&self, cx: &App) -> bool {
        self.pool_role.is_some()
            && !self.harness_locked(cx)
            && !self.pool_candidates(cx).iter().any(|(h, m)| {
                Some(*h) == self.effective_harness(cx)
                    && Some(m.id.as_str()) == self.effective_model_id(cx)
            })
    }

    pub(super) fn pool_controls(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let count = self.pool_candidates(cx).len();
        let status = if self.defaults.favorites.is_empty() && count > 0 {
            format!("Company router · {count} ready · Star models to narrow the pool")
        } else if self.defaults.favorites.is_empty() {
            "Company router · Star a connected model to start".to_string()
        } else if count == 0 {
            "No starred models available".to_string()
        } else {
            format!("Company router · {count} starred models available")
        };
        let mut buttons = div().flex().gap(px(3.0)).w_full();
        for (i, role) in [Role::Balanced, Role::Deep, Role::Fast, Role::Value]
            .into_iter()
            .enumerate()
        {
            let active = self.pool_role == Some(role);
            let label = format!("{role:?}");
            let mut button = div()
                .id(("auto-route", i))
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .role(gpui::Role::Button)
                .aria_label(format!("Company router · Auto {label}"))
                .rounded(px(6.0))
                .h(px(30.))
                .text_size(crate::typography::ui_rems(12.0))
                .bg(if active {
                    theme.element_active
                } else {
                    crate::theme::ink(0.04)
                })
                .text_color(if active { theme.accent } else { theme.text })
                .child(label);
            if count > 0 || active {
                button = button
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(|s| s.bg(theme.element_hover))
                    .focus_visible(|s| s.border_1().border_color(theme.accent))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_pool(role, cx)))
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                            cx.stop_propagation();
                            this.toggle_pool(role, cx);
                        }
                    }));
            } else {
                button = button.opacity(0.48);
            }
            buttons = buttons.child(button);
        }
        div()
            .h(px(64.))
            .flex_none()
            .px(px(9.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .text_color(theme.text_muted)
            .text_size(crate::typography::ui_rems(11.))
            .child(div().truncate().child(status))
            .child(buttons)
            .into_any_element()
    }

    fn toggle_pool(&mut self, role: Role, cx: &mut Context<Self>) {
        if self.pool_role == Some(role) {
            self.pool_role = None;
            cx.notify();
        } else {
            self.route_pool(role, cx);
        }
    }
}

pub(super) fn role_query(query: &str) -> Option<Role> {
    match query.to_ascii_lowercase().as_str() {
        "@" | "@default" | "@balanced" => Some(Role::Balanced),
        "@deep" => Some(Role::Deep),
        "@fast" => Some(Role::Fast),
        "@value" => Some(Role::Value),
        _ => None,
    }
}

impl Pickers {
    pub(super) fn route_summary(&self, cx: &App) -> AnyElement {
        let role = self
            .pool_role
            .map_or_else(|| "Selected".to_owned(), |r| format!("Auto · {r:?}"));
        let text = if self.pool_unavailable(cx) {
            "Pool unavailable · choose another model".to_string()
        } else if let Some(model) = self.selected_model(cx) {
            if self.is_company_work(cx) {
                format!("{role} · Company OS via OMP · {}", model.label)
            } else {
                format!("{role}   ·   {}", model.label)
            }
        } else {
            "Choose a model".to_string()
        };
        div()
            .flex_none()
            .h(px(40.))
            .px(px(9.))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded_full()
                    .px(px(12.))
                    .py(px(4.))
                    .truncate()
                    .text_center()
                    .text_size(crate::typography::ui_rems(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::white())
                    .bg(gpui::linear_gradient(
                        95.,
                        gpui::linear_color_stop(gpui::rgb(0x7744bc), 0.),
                        gpui::linear_color_stop(gpui::rgb(0xa43270), 1.),
                    ))
                    .child(text),
            )
            .into_any_element()
    }
}
