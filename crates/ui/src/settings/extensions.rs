//! Settings → Extensions: governed Company OS extension catalog.

use company_os_viewport::{
    ExtensionCatalogProjection, ExtensionEndpointProjection, ExtensionProjection,
};
use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, SharedString, Task, Window, div, prelude::*,
    px,
};
use serde_json::Value;
use zeron_rpc::methods;

use crate::popover::{self, Loadable};
use crate::settings::widgets;
use crate::state::AppState;
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtensionCatalogPresentation {
    Loading,
    Error,
    Empty,
    List { count: usize },
}

fn presentation(catalog: &Loadable<ExtensionCatalogProjection>) -> ExtensionCatalogPresentation {
    match catalog {
        Loadable::Idle | Loadable::Loading => ExtensionCatalogPresentation::Loading,
        Loadable::Error(_) => ExtensionCatalogPresentation::Error,
        Loadable::Ready(catalog) if catalog.extensions.is_empty() => {
            ExtensionCatalogPresentation::Empty
        }
        Loadable::Ready(catalog) => ExtensionCatalogPresentation::List {
            count: catalog.extensions.len(),
        },
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "trusted" => "Available",
        "reviewed" => "Reviewed",
        "staged" => "Awaiting approval",
        "disabled" | "revoked" | "quarantined" => "Unavailable",
        _ => "Policy pending",
    }
}

fn capability_summary(extension: &ExtensionProjection) -> String {
    let requested = extension.requested_capabilities.len();
    let granted = extension.granted_capabilities.len();
    match requested {
        0 => "No capabilities requested".to_owned(),
        1 => format!("{granted} of 1 capability approved"),
        _ => format!("{granted} of {requested} capabilities approved"),
    }
}

fn endpoint_summary(projection: &ExtensionEndpointProjection) -> String {
    match projection.schema.as_str() {
        company_os_viewport::EXTENSION_STORE_SCHEMA => projection
            .public
            .get("count")
            .and_then(Value::as_u64)
            .map(|count| format!("{count} reviewed extension(s)"))
            .unwrap_or_else(|| "reviewed catalog".to_owned()),
        company_os_viewport::EXTENSION_DOCTOR_SCHEMA => projection
            .public
            .get("healthy")
            .and_then(Value::as_bool)
            .map(|healthy| {
                if healthy {
                    "healthy"
                } else {
                    "attention required"
                }
            })
            .unwrap_or("diagnostics available")
            .to_owned(),
        company_os_viewport::EXTENSION_INSPECTION_SCHEMA => projection
            .public
            .get("permissions")
            .and_then(Value::as_object)
            .and_then(|permissions| permissions.get("missing"))
            .and_then(Value::as_array)
            .map(|missing| format!("{} permission(s) pending", missing.len()))
            .unwrap_or_else(|| "permissions inspected".to_owned()),
        company_os_viewport::EXTENSION_RUNTIME_SCHEMA => projection
            .public
            .get("safeMode")
            .and_then(Value::as_bool)
            .map(|enabled| {
                if enabled {
                    "third-party extensions disabled"
                } else {
                    "normal runtime"
                }
            })
            .unwrap_or("runtime updated")
            .to_owned(),
        _ => "governed response received".to_owned(),
    }
}

fn declarative_ui_summary(projection: &ExtensionEndpointProjection) -> Option<String> {
    let contract = projection.public.get("contract")?;
    let ui = contract.pointer("/spec/ui")?.as_object()?;
    let settings = ui
        .get("settings")
        .and_then(Value::as_array)
        .map(|values| values.len())
        .unwrap_or(0);
    let surfaces = ui
        .get("surfaces")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|surface| {
                    let id = surface.get("id").and_then(Value::as_str)?;
                    let kind = surface.get("kind").and_then(Value::as_str)?;
                    Some(format!("{id} ({kind})"))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(if surfaces.is_empty() {
        format!("{settings} declarative setting(s); no host surfaces")
    } else {
        format!(
            "{settings} declarative setting(s); surfaces: {}",
            surfaces.join(", ")
        )
    })
}

fn permission_detail(projection: &ExtensionEndpointProjection) -> Option<String> {
    let permissions = projection.public.get("permissions")?.as_object()?;
    let requested = permissions
        .get("requested")
        .and_then(Value::as_array)
        .map(|values| values.len())
        .unwrap_or(0);
    let granted = permissions
        .get("granted")
        .and_then(Value::as_array)
        .map(|values| values.len())
        .unwrap_or(0);
    let missing = permissions
        .get("missing")
        .and_then(Value::as_array)
        .map(|values| values.len())
        .unwrap_or(0);
    Some(format!(
        "{granted} of {requested} permission(s) approved; {missing} pending"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtensionLifecycleAction {
    Review,
    Enable,
    Quarantine,
    Disable,
    Remove,
}

impl ExtensionLifecycleAction {
    fn command(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Enable => "enable",
            Self::Quarantine => "quarantine",
            Self::Disable => "disable",
            Self::Remove => "remove",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Review => "Submit for review",
            Self::Enable => "Enable",
            Self::Quarantine => "Quarantine",
            Self::Disable => "Disable",
            Self::Remove => "Remove",
        }
    }

    fn destructive(self) -> bool {
        matches!(self, Self::Quarantine | Self::Disable | Self::Remove)
    }
}

fn allowed_actions(status: &str) -> &'static [ExtensionLifecycleAction] {
    use ExtensionLifecycleAction::*;
    match status {
        "staged" => &[Review, Quarantine, Remove],
        "reviewed" => &[Enable, Quarantine, Remove],
        "trusted" => &[Quarantine, Disable, Remove],
        "quarantined" => &[Disable, Remove],
        "disabled" => &[Remove],
        _ => &[],
    }
}

#[derive(Debug, Clone)]
struct PendingLifecycleAction {
    extension: ExtensionProjection,
    action: ExtensionLifecycleAction,
}

pub struct ExtensionsPage {
    state: Entity<AppState>,
    catalog: Loadable<ExtensionCatalogProjection>,
    load_task: Option<Task<()>>,
    selected: Option<(String, String)>,
    confirmation: Option<PendingLifecycleAction>,
    busy_action: Option<PendingLifecycleAction>,
    action_task: Option<Task<()>>,
    tool_task: Option<Task<()>>,
    inspection: Option<ExtensionEndpointProjection>,
    action_error: Option<SharedString>,
    action_success: Option<SharedString>,
}

impl ExtensionsPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let mut page = Self {
            state,
            catalog: Loadable::Idle,
            load_task: None,
            selected: None,
            confirmation: None,
            busy_action: None,
            action_task: None,
            tool_task: None,
            inspection: None,
            action_error: None,
            action_success: None,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.catalog = Loadable::Error("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.catalog = Loadable::Loading;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::LIST_COMPANY_EXTENSIONS, serde_json::json!({}))
                .await;
            this.update(cx, |page, cx| {
                page.catalog = match result {
                    Ok(value) => serde_json::from_value::<ExtensionCatalogProjection>(value)
                        .map(Loadable::Ready)
                        .unwrap_or_else(|error| Loadable::Error(error.to_string())),
                    Err(error) => Loadable::Error(error.to_string()),
                };
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn run_endpoint_action(
        &mut self,
        method: &'static str,
        params: Value,
        label: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.busy_action.is_some() {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.action_error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        self.action_error = None;
        self.action_success = None;
        self.tool_task = Some(cx.spawn(async move |this, cx| {
            let result = engine.client().call(method, params).await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(value) => match serde_json::from_value::<ExtensionEndpointProjection>(value)
                    {
                        Ok(projection) => {
                            if method == methods::INSPECT_COMPANY_EXTENSION {
                                page.inspection = Some(projection.clone());
                            }
                            page.action_success = Some(
                                format!(
                                    "{label} completed through Company OS ({})",
                                    endpoint_summary(&projection)
                                )
                                .into(),
                            );
                        }
                        Err(error) => page.action_error = Some(error.to_string().into()),
                    },
                    Err(error) => page.action_error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn discover_store(&mut self, cx: &mut Context<Self>) {
        self.run_endpoint_action(
            methods::LIST_COMPANY_EXTENSION_STORE,
            serde_json::json!({}),
            "Store discovery",
            cx,
        );
    }

    fn run_doctor(&mut self, cx: &mut Context<Self>) {
        self.run_endpoint_action(
            methods::GET_COMPANY_EXTENSION_DOCTOR,
            serde_json::json!({}),
            "Extension doctor",
            cx,
        );
    }

    fn inspect_selected(&mut self, cx: &mut Context<Self>) {
        let Some(extension) = self.selected_extension() else {
            self.action_error = Some("Select an extension before inspecting permissions".into());
            cx.notify();
            return;
        };
        self.run_endpoint_action(
            methods::INSPECT_COMPANY_EXTENSION,
            serde_json::json!({
                "extensionId": extension.extension_id,
                "version": extension.version,
            }),
            "Permission inspection",
            cx,
        );
    }

    fn enable_safe_mode(&mut self, cx: &mut Context<Self>) {
        self.run_endpoint_action(
            methods::SET_COMPANY_EXTENSION_SAFE_MODE,
            serde_json::json!({
                "enabled": true,
                "reason": "Operator enabled Extension Center safe mode",
            }),
            "Safe mode",
            cx,
        );
    }

    fn request_action(
        &mut self,
        extension: ExtensionProjection,
        action: ExtensionLifecycleAction,
        cx: &mut Context<Self>,
    ) {
        if self.busy_action.is_some() {
            return;
        }
        self.confirmation = Some(PendingLifecycleAction { extension, action });
        self.action_error = None;
        self.action_success = None;
        cx.notify();
    }

    fn confirm_action(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.confirmation.take() else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.action_error = Some("Company OS engine is not connected".into());
            cx.notify();
            return;
        };
        let params = serde_json::json!({
            "extensionId": pending.extension.extension_id,
            "version": pending.extension.version,
            "action": pending.action.command(),
            "expectedGenerationEpoch": pending.extension.generation_epoch,
        });
        self.busy_action = Some(pending.clone());
        self.action_error = None;
        self.action_success = None;
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::TRANSITION_COMPANY_EXTENSION, params)
                .await;
            this.update(cx, |page, cx| {
                page.busy_action = None;
                match result {
                    Ok(value) => {
                        match serde_json::from_value::<ExtensionCatalogProjection>(value) {
                            Ok(catalog) => {
                                page.catalog = Loadable::Ready(catalog);
                                page.action_success = Some(
                                    format!(
                                        "{} completed through Company OS",
                                        pending.action.label()
                                    )
                                    .into(),
                                );
                            }
                            Err(error) => page.action_error = Some(error.to_string().into()),
                        }
                    }
                    Err(error) => page.action_error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn selected_extension(&self) -> Option<ExtensionProjection> {
        let (extension_id, version) = self.selected.as_ref()?;
        self.catalog
            .ready()?
            .extensions
            .iter()
            .find_map(|extension| {
                (&extension.extension_id == extension_id && &extension.version == version)
                    .then(|| extension.clone())
            })
    }

    fn extension_rows(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(catalog) = self.catalog.ready() else {
            return Vec::new();
        };
        catalog
            .extensions
            .iter()
            .enumerate()
            .map(|(index, extension)| {
                let selected_extension_id = extension.extension_id.clone();
                let selected_version = extension.version.clone();
                let title = extension.extension_id.clone();
                let meta = vec![
                    div()
                        .child(SharedString::from(extension.publisher.clone()))
                        .into_any_element(),
                    div()
                        .child(SharedString::from(format!("v{}", extension.version)))
                        .into_any_element(),
                    div()
                        .child(SharedString::from(capability_summary(extension)))
                        .into_any_element(),
                ];
                let badge = if extension.status == "trusted" {
                    widgets::badge_active(theme, status_label(&extension.status))
                } else {
                    widgets::badge(theme, status_label(&extension.status))
                };
                widgets::card_row(theme, index == 0)
                    .id(("company-extension-row", index))
                    .cursor_pointer()
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.selected =
                            Some((selected_extension_id.clone(), selected_version.clone()));
                        page.action_error = None;
                        page.action_success = None;
                        page.inspection = None;
                        cx.notify();
                    }))
                    .child(widgets::row_tile(theme, crate::icons::WIDGET))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(widgets::row_title(theme, title))
                            .child(widgets::meta_line(theme, meta)),
                    )
                    .child(badge)
                    .into_any_element()
            })
            .collect()
    }

    fn render_detail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let extension = self.selected_extension()?;
        let busy = self.busy_action.is_some();
        let action_buttons = allowed_actions(&extension.status)
            .iter()
            .copied()
            .enumerate()
            .map(|(index, action)| {
                let target = extension.clone();
                let button = if action.destructive() {
                    popover::btn_danger(theme, action.label())
                } else {
                    popover::btn_primary(theme, action.label())
                };
                button
                    .id(("extension-lifecycle-action", index))
                    .when(busy, |element| element.opacity(0.5))
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.request_action(target.clone(), action, cx)
                    }))
            })
            .collect::<Vec<_>>();
        let busy_message = self.busy_action.as_ref().map(|pending| {
            format!(
                "{} {} through Company OS…",
                pending.action.label(),
                pending.extension.extension_id
            )
        });
        let ui_summary = self.inspection.as_ref().and_then(declarative_ui_summary);
        let permission_detail = self.inspection.as_ref().and_then(permission_detail);

        Some(
            widgets::section_card(theme)
                .p(px(20.0))
                .child(widgets::field_label(theme, extension.extension_id.clone()))
                .child(
                    div()
                        .mt(px(4.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from(format!(
                            "{} · v{} · {}",
                            extension.publisher,
                            extension.version,
                            status_label(&extension.status)
                        ))),
                )
                .child(
                    div()
                        .mt(px(12.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted.opacity(0.8))
                        .child(SharedString::from(capability_summary(&extension))),
                )
                .child(
                    div()
                        .mt(px(6.0))
                        .text_size(px(11.5))
                        .text_color(theme.text_muted.opacity(0.55))
                        .child(SharedString::from(
                            "Stage and Update use signed-artifact admission with immutable digests and expected-version fencing.",
                        )),
                )
                .when_some(ui_summary, |element, summary| {
                    element.child(
                        div()
                            .mt(px(10.0))
                            .text_size(px(11.5))
                            .text_color(theme.text_muted.opacity(0.75))
                            .child(SharedString::from(format!(
                                "Declarative UI contract: {summary}"
                            ))),
                    )
                })
                .when_some(permission_detail, |element, summary| {
                    element.child(
                        div()
                            .mt(px(4.0))
                            .text_size(px(11.5))
                            .text_color(theme.text_muted.opacity(0.75))
                            .child(SharedString::from(format!(
                                "Permission contract: {summary}"
                            ))),
                    )
                })
                .when_some(busy_message, |element, message| {
                    element.child(
                        div()
                            .mt(px(12.0))
                            .text_size(px(12.0))
                            .text_color(theme.text_muted)
                            .child(SharedString::from(message)),
                    )
                })
                .when_some(self.action_error.clone(), |element, message| {
                    element.child(widgets::error_strip(theme, message))
                })
                .when_some(self.action_success.clone(), |element, message| {
                    element.child(
                        div()
                            .mt(px(16.0))
                            .px(px(16.0))
                            .py(px(10.0))
                            .rounded(px(10.0))
                            .bg(theme.success.opacity(0.08))
                            .text_size(px(12.0))
                            .text_color(theme.success_muted)
                            .child(message),
                    )
                })
                .child(
                    div()
                        .mt(px(16.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(
                            popover::btn_ghost(theme, "Inspect permissions", "extension-inspect")
                                .id("extension-inspect")
                                .when(busy, |element| element.opacity(0.5))
                                .on_click(cx.listener(|page, _, _, cx| page.inspect_selected(cx))),
                        )
                        .children(action_buttons),
                )
                .into_any_element(),
        )
    }

    fn render_confirmation(
        &mut self,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.confirmation.clone()?;
        let theme = Theme::of(cx).clone();
        let body = if pending.action == ExtensionLifecycleAction::Remove {
            format!(
                "{} v{} will be permanently revoked. Company OS will preserve its audit history.",
                pending.extension.extension_id, pending.extension.version
            )
        } else {
            format!(
                "Company OS will {} {} v{} and record a governance receipt.",
                pending.action.command(),
                pending.extension.extension_id,
                pending.extension.version
            )
        };
        let confirm = if pending.action.destructive() {
            popover::btn_danger(&theme, pending.action.label())
        } else {
            popover::btn_primary(&theme, pending.action.label())
        };
        let card = popover::dialog_card(&theme)
            .child(popover::dialog_title(&theme, "Confirm extension action"))
            .child(div().mt(px(6.0)).child(popover::dialog_body(&theme, body)))
            .child(
                div()
                    .mt(px(16.0))
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        popover::btn_ghost(&theme, "Cancel", "extension-action-cancel")
                            .id("extension-action-cancel")
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.confirmation = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        confirm
                            .id("extension-action-confirm")
                            .on_click(cx.listener(|page, _, _, cx| page.confirm_action(cx))),
                    ),
            )
            .into_any_element();
        Some(popover::modal("extension-action-dialog", viewport, card))
    }

    fn render_tools(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .mt(px(16.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .child(
                widgets::ghost_action(theme)
                    .id("extensions-store-discover")
                    .hover(|style| widgets::ghost_hover(theme, style))
                    .on_click(cx.listener(|page, _, _, cx| page.discover_store(cx)))
                    .child(SharedString::from("Discover reviewed store")),
            )
            .child(
                widgets::ghost_action(theme)
                    .id("extensions-doctor")
                    .hover(|style| widgets::ghost_hover(theme, style))
                    .on_click(cx.listener(|page, _, _, cx| page.run_doctor(cx)))
                    .child(SharedString::from("Run extension doctor")),
            )
            .child(
                widgets::ghost_action(theme)
                    .id("extensions-safe-mode")
                    .hover(|style| widgets::ghost_hover(theme, style))
                    .on_click(cx.listener(|page, _, _, cx| page.enable_safe_mode(cx)))
                    .child(SharedString::from("Enable safe mode")),
            )
            .when_some(self.action_error.clone(), |element, message| {
                element.child(widgets::error_strip(theme, message))
            })
            .when_some(self.action_success.clone(), |element, message| {
                element.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme.success_muted)
                        .child(message),
                )
            })
            .into_any_element()
    }
}

impl Render for ExtensionsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let state = presentation(&self.catalog);
        let body: AnyElement = match state {
            ExtensionCatalogPresentation::Loading => widgets::section_card(&theme)
                .p(px(16.0))
                .child(popover::skeleton_rows(
                    "extensions-skeleton",
                    &theme,
                    3,
                    cx.entity_id(),
                    cx,
                ))
                .into_any_element(),
            ExtensionCatalogPresentation::Error => {
                let message = match &self.catalog {
                    Loadable::Error(message) => message.clone(),
                    _ => "Company OS extensions could not be loaded".into(),
                };
                div()
                    .mt(px(24.0))
                    .child(widgets::error_strip(&theme, message))
                    .child(
                        widgets::ghost_action(&theme)
                            .id("extensions-retry")
                            .mt(px(8.0))
                            .hover(|style| widgets::ghost_hover(&theme, style))
                            .on_click(cx.listener(|page, _, _, cx| page.load(cx)))
                            .child(SharedString::from("Retry")),
                    )
                    .into_any_element()
            }
            ExtensionCatalogPresentation::Empty => div()
                .mt(px(96.0))
                .flex()
                .flex_col()
                .items_center()
                .text_center()
                .child(
                    crate::icons::icon(crate::icons::WIDGET)
                        .size(px(28.0))
                        .text_color(theme.text_muted.opacity(0.25)),
                )
                .child(
                    div()
                        .mt(px(12.0))
                        .text_size(px(14.0))
                        .text_color(theme.text_muted)
                        .child(SharedString::from("No extensions available")),
                )
                .child(
                    div()
                        .mt(px(4.0))
                        .text_size(px(12.0))
                        .text_color(theme.text_muted.opacity(0.65))
                        .child(SharedString::from(
                            "Your company has not made any extensions available yet.",
                        )),
                )
                .into_any_element(),
            ExtensionCatalogPresentation::List { .. } => widgets::section_card(&theme)
                .children(self.extension_rows(&theme, cx))
                .into_any_element(),
        };
        let count = match state {
            ExtensionCatalogPresentation::List { count } => Some(count),
            _ => None,
        };

        let detail = self.render_detail(&theme, cx);
        let confirmation = self.render_confirmation(window.viewport_size(), cx);

        div()
            .id("extensions-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                widgets::page_column()
                    .child(widgets::page_header(&theme, "Extensions", count))
                    .child(widgets::page_subtitle(
                        &theme,
                        "Tools available through your company's Company OS policy.",
                    ))
                    .child(self.render_tools(&theme, cx))
                    .child(body)
                    .when_some(detail, |element, detail| element.child(detail)),
            )
            .when_some(confirmation, |element, confirmation| {
                element.child(confirmation)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(extensions: Vec<ExtensionProjection>) -> ExtensionCatalogProjection {
        ExtensionCatalogProjection {
            company_id: "3f79d8d7-56e8-4e3a-912a-e5819608ab7b".into(),
            extensions,
        }
    }

    #[test]
    fn extension_settings_has_loading_error_empty_and_list_states() {
        assert_eq!(
            presentation(&Loadable::Loading),
            ExtensionCatalogPresentation::Loading
        );
        assert_eq!(
            presentation(&Loadable::Error("offline".into())),
            ExtensionCatalogPresentation::Error
        );
        assert_eq!(
            presentation(&Loadable::Ready(catalog(Vec::new()))),
            ExtensionCatalogPresentation::Empty
        );
        assert_eq!(
            presentation(&Loadable::Ready(catalog(vec![ExtensionProjection {
                extension_id: "com.acme.invoice-helper".into(),
                version: "2.4.1".into(),
                publisher: "Acme Finance".into(),
                status: "trusted".into(),
                generation_epoch: 7,
                requested_capabilities: vec!["company.tasks.read".into()],
                granted_capabilities: vec!["company.tasks.read".into()],
            }]))),
            ExtensionCatalogPresentation::List { count: 1 }
        );
    }

    #[test]
    fn company_policy_status_is_presented_in_plain_language() {
        assert_eq!(status_label("trusted"), "Available");
        assert_eq!(status_label("reviewed"), "Reviewed");
        assert_eq!(status_label("staged"), "Awaiting approval");
        assert_eq!(status_label("quarantined"), "Unavailable");
    }

    #[test]
    fn allowed_extension_lifecycle_actions_follow_company_policy() {
        use ExtensionLifecycleAction::*;
        assert_eq!(allowed_actions("staged"), &[Review, Quarantine, Remove]);
        assert_eq!(allowed_actions("reviewed"), &[Enable, Quarantine, Remove]);
        assert_eq!(allowed_actions("trusted"), &[Quarantine, Disable, Remove]);
        assert_eq!(allowed_actions("quarantined"), &[Disable, Remove]);
        assert_eq!(allowed_actions("disabled"), &[Remove]);
        assert!(allowed_actions("revoked").is_empty());
    }
}
