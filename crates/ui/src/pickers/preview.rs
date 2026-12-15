//! Draw and interact with the native picker without starting a provider or connecting to a company.
use super::*;

struct Preview(Entity<Pickers>);

impl Preview {
    fn new(cx: &mut Context<Self>) -> Self {
        let state = cx.new(|_| AppState::new());
        Self(cx.new(|cx| {
            let mut picker = Pickers::new(state, cx);
            Self::catalog(&mut picker);
            picker
        }))
    }

    fn catalog(picker: &mut Pickers) {
        picker.defaults = ComposerDefaults::default();
        picker.config.harness = Some(HarnessId::CompanyOs);
        picker.config.model = Some("deepseek/deepseek-v4-pro".into());
        let mut descriptors = Vec::new();
        for (id, name, rows) in [
            (
                HarnessId::CompanyOs,
                "Company OS",
                &[
                    ("deepseek/deepseek-v4-pro", "DeepSeek V4 Pro"),
                    ("deepseek/deepseek-v4-flash", "DeepSeek V4 Flash"),
                ][..],
            ),
            (
                HarnessId::Codex,
                "Codex",
                &[
                    ("gpt-6.2-astra", "GPT-6.2 Astra"),
                    ("gpt-6.2-sol", "GPT-6.2 Sol"),
                    ("gpt-6.1-terra", "GPT-6.1 Terra"),
                    ("gpt-6-sol", "GPT-6 Sol"),
                    ("gpt-6-luna", "GPT-6 Luna"),
                ][..],
            ),
        ] {
            descriptors.push(HarnessDescriptor {
                id,
                name: name.into(),
                installed: true,
                can_install: false,
                enabled: Some(true),
                reasoning_levels: vec![],
                steering_mode: zeron_proto::SteeringMode::StepBoundary,
                supports_steering: false,
            });
            let models = rows
                .iter()
                .map(|&(model, label)| {
                    picker.defaults.toggle_favorite(id, model);
                    Model {
                        id: model.into(),
                        label: label.into(),
                        description: None,
                        reasoning_levels: vec![ReasoningLevel::Medium, ReasoningLevel::High],
                        options: vec![],
                        readiness: ModelReadiness::Ready,
                    }
                })
                .collect();
            picker.models.insert(id, Loadable::Ready(models));
            picker.confirmed_models.insert(id);
        }
        picker.harnesses = Loadable::Ready(descriptors);
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .size_full()
            .bg(theme.bg)
            .text_color(theme.text)
            .relative()
            .child(
                div()
                    .absolute()
                    .left(px(180.))
                    .bottom(px(80.))
                    .child(self.0.clone()),
            )
    }
}

fn init(cx: &mut App) {
    cx.set_global(Theme::dark());
    crate::composer::init(cx, Default::default());
}

#[gpui::test]
fn directory_search_preserves_real_models_and_excludes_unconnected_routes(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        init(cx);
        let preview = cx.new(Preview::new);
        let picker = preview.read(cx).0.clone();
        picker.update(cx, |picker, cx| {
            picker.model_rail = ModelRail::All;
            picker
                .search
                .update(cx, |input, cx| input.set_text("deepseek", cx));
            let rows = picker.model_rows(cx);
            let direct = rows.iter().filter(|r| r.model.id.starts_with("deepseek/"));
            assert_eq!(direct.clone().count(), 4);
            assert_eq!(direct.filter(|r| r.model.readiness.selectable()).count(), 2);
            let ix = rows
                .iter()
                .position(|r| r.model.id == "deepseek/deepseek-flash")
                .unwrap();
            picker.activate_model_index(ix, cx);
            assert_eq!(
                picker.resolved(cx).model.as_deref(),
                Some("deepseek/deepseek-v4-pro")
            );
        });
    });
}

#[gpui::test]
fn company_frontier_selects_a_governed_model(cx: &mut gpui::TestAppContext) {
    cx.update(init);
    let (preview, cx) = cx.add_window_view(|_, cx| Preview::new(cx));
    let size = gpui::size(px(1250.), px(800.));
    cx.simulate_resize(size);
    cx.update(|window, cx| window.draw(cx).clear());
    let picker = cx.update(|_, cx| preview.read(cx).0.clone());
    cx.update(|window, cx| picker.update(cx, |picker, cx| picker.open_model_menu(window, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let chart = cx
        .debug_bounds("company-frontier")
        .expect("frontier beside the list");
    assert!(
        chart.left() >= px(0.)
            && chart.right() <= size.width
            && chart.top() >= px(0.)
            && chart.bottom() <= size.height,
        "chart outside window: {chart:?}"
    );
    let point = cx
        .debug_bounds("company-frontier-point-2")
        .expect("Codex Astra point");
    assert!(chart.contains(&point.center()));
    cx.simulate_click(point.center(), gpui::Modifiers::default());
    cx.update(|_, cx| {
        let config = picker.read(cx).resolved(cx).chat_config().unwrap();
        assert_eq!(config.harness, HarnessId::Codex);
        assert_eq!(config.model.as_deref(), Some("gpt-6.2-astra"));
    });
    #[cfg(all(target_os = "macos", feature = "appshots-fixture"))]
    if let Some(path) = std::env::var_os("COMPANY_FRONTIER_PNG") {
        capture(path.into()).unwrap();
    }
}

#[cfg(all(target_os = "macos", feature = "appshots-fixture"))]
fn capture(path: PathBuf) -> anyhow::Result<()> {
    use std::sync::Arc;
    let mut cx = gpui::HeadlessAppContext::with_platform(
        gpui_platform::current_platform(true).text_system(),
        Arc::new(crate::icons::Assets),
        gpui_platform::current_headless_renderer,
    );
    let (state, composer) = cx.update(|cx| {
        gpui_base::init(cx);
        init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| AppState::new());
        state.update(cx, |state, cx| {
            state.local_device_id = Some("local".into());
            state.apply_spaces(sample_spaces());
            state.select_space(Some("studio".into()), cx);
        });
        let composer = cx.new(|cx| crate::composer::Composer::new(state.clone(), cx));
        composer.update(cx, |composer, cx| {
            composer.set_available_width(1040., cx);
            composer.prepare_company_work(cx);
            composer
                .pickers()
                .update(cx, |picker, _| Preview::catalog(picker));
        });
        (state, composer)
    });
    let window = cx.open_window(gpui::size(px(1040.), px(910.)), |_, cx| {
        cx.new(|cx| {
            let mut page = crate::company::CompanyHomePage::new(state, composer.clone(), cx);
            crate::company::example_home(&mut page, cx);
            page
        })
    })?;
    cx.update_window(window.into(), |_, w, cx| w.draw(cx).clear())?;
    cx.run_until_parked();
    cx.update_window(window.into(), |_, w, cx| w.draw(cx).clear())?;
    cx.capture_screenshot(window.into())?
        .save(path.with_file_name("company-home.png"))?;
    window.update(&mut cx, |_, w, cx| {
        let picker = composer.read(cx).pickers().clone();
        picker.update(cx, |picker, cx| picker.toggle(PickerKind::Space, w, cx))
    })?;
    cx.run_until_parked();
    cx.update_window(window.into(), |_, w, cx| w.draw(cx).clear())?;
    cx.capture_screenshot(window.into())?
        .save(path.with_file_name("company-projects.png"))?;
    window.update(&mut cx, |_, _, cx| {
        let picker = composer.read(cx).pickers().clone();
        picker.update(cx, |picker, cx| picker.close(cx))
    })?;
    window.update(&mut cx, |_, w, cx| {
        let picker = composer.read(cx).pickers().clone();
        picker.update(cx, |picker, cx| picker.open_model_menu(w, cx))
    })?;
    cx.run_until_parked();
    cx.advance_clock(Duration::from_millis(300));
    cx.update_window(window.into(), |_, w, cx| w.draw(cx).clear())?;
    cx.capture_screenshot(window.into())?.save(path)?;
    Ok(())
}

#[gpui::test]
fn native_pool_routes_confirmed_stars_and_keeps_pins_fixed(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        init(cx);
        let preview = cx.new(Preview::new);
        let picker = preview.read(cx).0.clone();
        picker.update(cx, |picker, cx| {
            use super::pool_score::Role;
            picker.route_pool(Role::Deep, cx);
            let selected = picker.resolved(cx).chat_config().unwrap();
            assert_eq!(selected.harness, HarnessId::Codex);
            assert_eq!(selected.model.as_deref(), Some("gpt-6.2-astra"));
            picker.route_pool(Role::Fast, cx);
            assert_eq!(
                picker.resolved(cx).model.as_deref(),
                Some("deepseek/deepseek-v4-flash")
            );
            picker.route_pool(Role::Value, cx);
            assert_eq!(picker.resolved(cx).model.as_deref(), Some("gpt-6-luna"));
            picker.route_pool(Role::Balanced, cx);
            let best = picker.resolved(cx).model.unwrap();
            let codex = picker.models[&HarnessId::Codex].ready().unwrap().clone();
            let mut limited = codex.clone();
            for model in &mut limited {
                model.readiness = ModelReadiness::QuotaExhausted {
                    message: "Limit".into(),
                    retry_at: None,
                };
            }
            picker.apply_model_catalog(HarnessId::Codex, Loadable::Ready(limited), cx);
            assert_eq!(picker.resolved(cx).harness, Some(HarnessId::CompanyOs));
            let fallback = picker.resolved(cx).model.unwrap();
            picker.pick_model(fallback.clone(), cx);
            picker.apply_model_catalog(HarnessId::Codex, Loadable::Ready(codex), cx);
            assert_eq!(
                picker.resolved(cx).model.as_deref(),
                Some(fallback.as_str())
            );
            picker.route_pool(Role::Balanced, cx);
            assert_eq!(picker.resolved(cx).model, Some(best));
        });
    });
}

#[gpui::test]
fn native_pool_rejects_unconfirmed_and_signed_out_members(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        init(cx);
        let preview = cx.new(Preview::new);
        let picker = preview.read(cx).0.clone();
        picker.update(cx, |picker, cx| {
            picker.confirmed_models.remove(&HarnessId::Codex);
            picker.route_pool(pool_score::Role::Deep, cx);
            assert_eq!(picker.resolved(cx).harness, Some(HarnessId::CompanyOs));
            let mut signed_out = picker.models[&HarnessId::CompanyOs]
                .ready()
                .unwrap()
                .clone();
            for model in &mut signed_out {
                model.readiness = ModelReadiness::LoginRequired {
                    message: "Sign in".into(),
                };
            }
            picker.apply_model_catalog(HarnessId::CompanyOs, Loadable::Ready(signed_out), cx);
            assert!(picker.run_selection_blocked(cx));
        });
    });
}

#[gpui::test]
fn duplicate_project_names_can_be_selected_by_parent(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        init(cx);
        let state = cx.new(|_| {
            let mut state = AppState::new();
            state.local_device_id = Some("local".into());
            state.apply_spaces(sample_spaces());
            state
        });
        let picker = cx.new(|cx| Pickers::new(state.clone(), cx));
        picker.update(cx, |picker, cx| {
            picker.open.open(PickerKind::Space);
            picker
                .search
                .update(cx, |input, cx| input.set_text("studio", cx));
            picker.active = 0;
            picker.on_search_submit(cx);
        });
        assert_eq!(
            state.read(cx).selected_space_row().map(|s| s.path.as_str()),
            Some("/studio/tmp")
        );
    });
}

fn sample_spaces() -> Vec<Space> {
    ["bakery", "studio"]
        .into_iter()
        .map(|name| Space {
            repository_id: None,
            id: name.into(),
            device_id: "local".into(),
            path: format!("/{name}/tmp"),
            name: None,
            git_detected: false,
            git_checked_at: None,
            checkout_id: None,
            created_at: chrono::Utc::now(),
        })
        .collect()
}

#[gpui::test]
fn provider_scope_browses_until_a_model_is_chosen(cx: &mut gpui::TestAppContext) {
    cx.update(init);
    let (preview, cx) = cx.add_window_view(|_, cx| Preview::new(cx));
    cx.simulate_resize(gpui::size(px(1250.), px(800.)));
    cx.update(|window, cx| window.draw(cx).clear());
    let picker = cx.update(|_, cx| preview.read(cx).0.clone());
    cx.update(|window, cx| picker.update(cx, |picker, cx| picker.open_model_menu(window, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let provider = cx
        .debug_bounds("model-provider-1")
        .expect("named Codex scope");
    cx.simulate_click(provider.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear();
        let p = picker.read(cx);
        assert_eq!(p.resolved(cx).harness, Some(HarnessId::CompanyOs));
        assert_eq!(
            p.resolved(cx).model.as_deref(),
            Some("deepseek/deepseek-v4-pro")
        );
        assert_eq!(p.model_rows(cx).len(), 5);
        assert!(
            p.model_rows(cx)
                .iter()
                .all(|row| row.harness == HarnessId::Codex)
        );
    });
    let first = cx
        .debug_bounds("model-choice-0")
        .expect("visible first Codex model");
    cx.simulate_click(first.center(), gpui::Modifiers::default());
    cx.update(|_, cx| {
        let chosen = picker.read(cx).resolved(cx);
        assert_eq!(chosen.harness, Some(HarnessId::Codex));
        assert_eq!(chosen.model.as_deref(), Some("gpt-6.2-astra"));
    });
}

#[gpui::test]
fn recent_scope_only_offers_used_routes_and_never_catalog_fallbacks(cx: &mut gpui::TestAppContext) {
    cx.update(init);
    let (preview, cx) = cx.add_window_view(|_, cx| Preview::new(cx));
    cx.simulate_resize(gpui::size(px(620.), px(650.)));
    cx.update(|window, cx| window.draw(cx).clear());
    let picker = cx.update(|_, cx| preview.read(cx).0.clone());
    cx.update(|window, cx| {
        picker.update(cx, |picker, cx| {
            picker.open_model_menu(window, cx);
            picker.recent_models = vec![
                (HarnessId::Codex, "gpt-6-luna".into()),
                (HarnessId::CompanyOs, "removed".into()),
                (HarnessId::CompanyOs, "deepseek/deepseek-v4-flash".into()),
            ];
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    let tab = cx
        .debug_bounds("model-recent")
        .expect("history scope in narrow picker");
    assert!(tab.right() <= px(620.));
    cx.simulate_click(tab.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        let rows = picker.read(cx).model_rows(cx);
        assert_eq!(
            rows.iter().map(|r| r.model.id.as_str()).collect::<Vec<_>>(),
            ["gpt-6-luna", "deepseek/deepseek-v4-flash"]
        );
        picker.update(cx, |p, cx| {
            p.search.update(cx, |input, cx| input.set_text("sol", cx));
            assert!(p.model_rows(cx).is_empty());
        });
    });
}

fn omp_subscription(picker: &Pickers) -> Model {
    let mut model = picker.models[&HarnessId::Codex].ready().unwrap()[0].clone();
    model.id = format!("openai-codex/{}", model.id);
    model
}

#[gpui::test]
fn auto_uses_company_omp_for_the_same_subscription_only_while_live(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        init(cx);
        let preview = cx.new(Preview::new);
        let picker = preview.read(cx).0.clone();
        picker.update(cx, |picker, cx| {
            picker.defaults.favorites.clear();
            let omp = omp_subscription(picker);
            picker.apply_model_catalog(
                HarnessId::CompanyOs,
                Loadable::Ready(vec![omp.clone()]),
                cx,
            );
            picker.route_pool(pool_score::Role::Deep, cx);
            let chat = picker.resolved(cx).chat_config().unwrap();
            assert_eq!(chat.harness, HarnessId::CompanyOs);
            assert_eq!(chat.model.as_deref(), Some(omp.id.as_str()));
            assert!(picker.is_company_work(cx));
            assert!(!picker.run_selection_blocked(cx));

            picker.apply_model_catalog(HarnessId::CompanyOs, Loadable::Error("offline".into()), cx);
            assert_eq!(picker.resolved(cx).harness, Some(HarnessId::Codex));
            let mut limited = omp.clone();
            limited.readiness = ModelReadiness::QuotaExhausted {
                message: "Limit".into(),
                retry_at: None,
            };
            picker.apply_model_catalog(HarnessId::CompanyOs, Loadable::Ready(vec![limited]), cx);
            assert_eq!(picker.resolved(cx).harness, Some(HarnessId::Codex));
            picker
                .defaults
                .toggle_favorite(HarnessId::Codex, "gpt-6.2-astra");
            picker.apply_model_catalog(HarnessId::CompanyOs, Loadable::Ready(vec![omp]), cx);
            assert_eq!(picker.resolved(cx).harness, Some(HarnessId::Codex));
        });
    });
}

#[gpui::test]
fn company_draft_uses_ready_omp_subscription_without_replacing_a_pin(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        init(cx);
        let preview = cx.new(Preview::new);
        let picker = preview.read(cx).0.clone();
        picker.update(cx, |picker, cx| {
            picker.defaults = ComposerDefaults::default();
            picker.config = DraftConfig::default();
            picker
                .defaults
                .remember_model(HarnessId::Codex, "gpt-6.2-astra".into(), "GPT".into());
            picker.defaults.remember_model(
                HarnessId::CompanyOs,
                "company-os-policy".into(),
                "Policy".into(),
            );
            let omp = omp_subscription(picker);
            let mut free = omp.clone();
            free.id = "openrouter/openrouter/free".into();
            free.readiness = ModelReadiness::LoginRequired {
                message: "Sign in".into(),
            };
            picker.apply_model_catalog(
                HarnessId::CompanyOs,
                Loadable::Ready(vec![free.clone(), omp.clone()]),
                cx,
            );
            picker.prepare_company_work(cx);
            let chat = picker.resolved(cx).chat_config().unwrap();
            assert_eq!(chat.harness, HarnessId::CompanyOs);
            assert_eq!(chat.model.as_deref(), Some(omp.id.as_str()));

            // Restoring policy availability restores policy for an unpinned draft.
            let mut available = free.clone();
            available.readiness = ModelReadiness::Ready;
            picker.apply_model_catalog(
                HarnessId::CompanyOs,
                Loadable::Ready(vec![available, omp.clone()]),
                cx,
            );
            assert_eq!(picker.resolved(cx).model.as_deref(), Some(free.id.as_str()));
            picker.apply_model_catalog(
                HarnessId::CompanyOs,
                Loadable::Ready(vec![free.clone(), omp]),
                cx,
            );
            picker.pick_model(free.id.clone(), cx);
            picker.prepare_company_work(cx);
            assert_eq!(picker.resolved(cx).model, Some(free.id));
            assert!(picker.run_selection_blocked(cx));
        });
    });
}
