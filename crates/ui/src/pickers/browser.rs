//! Provider and history scopes only change the rows being browsed.
//! Activation remains on the normal host-confirmed selection path.
use super::*;

impl ModelRail {
    pub(super) fn provider(self, selected: Option<HarnessId>) -> Option<HarnessId> {
        match self {
            Self::Provider(id) => Some(id),
            _ => selected,
        }
    }
}

impl Pickers {
    pub(super) fn browse_scope(&mut self, scope: ModelRail, cx: &mut Context<Self>) {
        self.close_config();
        self.setting_menu = None;
        self.cancel_setting_hover();
        self.model_rail = scope;
        if let ModelRail::Provider(h) = scope {
            self.ensure_models(h, false, cx);
        }
        self.active = 0;
        self.model_scroll_base().set_offset(gpui::Point::default());
        cx.notify();
    }

    pub(super) fn scope_list(
        &self,
        descriptors: &[HarnessDescriptor],
        wide: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut choices = vec![
            (
                ModelRail::All,
                "All models".to_string(),
                crate::icons::LIST,
                None,
            ),
            (
                ModelRail::Recent,
                "Recent".to_string(),
                crate::icons::CLOCK_CIRCLE,
                Some(self.recent_models.len()),
            ),
            (
                ModelRail::Favorites,
                "Favorites".to_string(),
                crate::icons::STAR,
                Some(self.defaults.favorites.len()),
            ),
            (
                ModelRail::Ready,
                "Ready".to_string(),
                crate::icons::QUEUE_CHECK,
                None,
            ),
        ];
        let provider_start = choices.len();
        for d in descriptors {
            let count = self
                .models
                .get(&d.id)
                .and_then(Loadable::ready)
                .map(Vec::len);
            choices.push((
                ModelRail::Provider(d.id),
                d.name.to_string(),
                harness_brand_icon(d.id).0,
                count,
            ));
        }
        let current = match self.model_rail {
            ModelRail::Harness => self
                .effective_harness(cx)
                .map(ModelRail::Provider)
                .unwrap_or(ModelRail::Harness),
            scope => scope,
        };
        let mut rail = div()
            .id("model-provider-rail")
            .flex_none()
            .flex()
            .gap(px(2.))
            .p(px(5.))
            .border_color(crate::theme::hairline(0.09))
            .when(wide, |e| {
                e.w(px(149.))
                    .h_full()
                    .flex_col()
                    .border_r_1()
                    .overflow_y_scroll()
            })
            .when(!wide, |e| {
                e.h(px(40.)).flex_row().border_b_1().overflow_x_scroll()
            });
        for (ix, (scope, name, icon, count)) in choices.into_iter().enumerate() {
            let selected = scope == current;
            let debug = match scope {
                ModelRail::Provider(_) => format!("model-provider-{}", ix - provider_start),
                ModelRail::Ready => "model-ready".to_owned(),
                ModelRail::Recent => "model-recent".to_owned(),
                _ => format!("model-scope-{ix}"),
            };
            let color = if selected {
                theme.accent
            } else {
                theme.text_muted
            };
            let tab = div()
                .id(("model-scope", ix))
                .debug_selector(move || debug.clone())
                .role(gpui::Role::Button)
                .aria_label(name.clone())
                .flex_none()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(7.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(if selected {
                    theme.text
                } else {
                    theme.text_muted
                })
                .when(selected, |e| e.bg(theme.element_active))
                .when(!selected, |e| e.hover(|s| s.bg(crate::theme::ink(0.06))))
                .child(
                    crate::icons::icon(icon)
                        .size(px(14.))
                        .flex_none()
                        .text_color(color),
                )
                .child(
                    div()
                        .when(wide, |e| e.flex_1().min_w_0().truncate())
                        .child(name),
                )
                .when_some(count.filter(|_| wide), |e, n| {
                    e.child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(color)
                            .child(n.to_string()),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| this.browse_scope(scope, cx)));
            rail = rail.child(tab);
        }
        rail.into_any_element()
    }
}

pub(super) fn columns(row: Option<&ModelRowData>, width: f32, theme: &Theme) -> gpui::Div {
    let mut out = div()
        .flex_none()
        .flex()
        .items_center()
        .text_size(px(11.))
        .text_color(theme.text_muted);
    let metrics = row
        .map(|r| pool::metrics(r.harness, &r.model.id))
        .unwrap_or_default();
    let fields = [
        ("Int", 32., metrics.int.map(|n| format!("{n:.0}")), 0.),
        ("t/s", 38., metrics.tps.map(|n| format!("{n:.0}")), 850.),
        (
            "Ctx",
            46.,
            row.and_then(|r| directory::context(r.harness, &r.model.id))
                .map(|n| {
                    if n >= 1_000_000 {
                        format!("{:.1}M", n as f64 / 1e6)
                    } else if n >= 1000 {
                        format!("{}k", n / 1000)
                    } else {
                        n.to_string()
                    }
                }),
            1020.,
        ),
        ("$/M", 55., metrics.price.map(|n| format!("{n:.3}")), 935.),
    ];
    for (label, w, value, min) in fields {
        if width >= min {
            let text = if row.is_none() {
                label.to_owned()
            } else {
                value.unwrap_or_else(|| "—".into())
            };
            out = out.child(
                div()
                    .w(px(w))
                    .flex_none()
                    .text_right()
                    .truncate()
                    .child(text),
            );
        }
    }
    out
}
