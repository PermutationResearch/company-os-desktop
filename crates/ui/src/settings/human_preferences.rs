//! Settings → Memory & preferences: the authenticated human's reviewed
//! Company OS working preferences. This is a view of the canonical ledger, not
//! a second local memory store.

use std::collections::{BTreeMap, HashSet};

use gpui::{
    Context, Entity, Render, SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeron_rpc::methods;

use crate::composer::{ComposerInput, ComposerInputEvent};
use crate::popover;
use crate::settings::widgets;
use crate::state::AppState;
use crate::theme::Theme;

#[derive(Debug, Clone, Deserialize)]
struct PreferenceEvent {
    id: String,
    event_seq: i64,
    category: String,
    preference_key: String,
    value: Option<String>,
    action: String,
    predecessor_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PreferenceSnapshot {
    events: Vec<PreferenceEvent>,
}

pub struct HumanPreferencesPage {
    state: Entity<AppState>,
    scroll: widgets::PageScroll,
    events: Vec<PreferenceEvent>,
    loading: bool,
    saving: bool,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    form_open: bool,
    editing: Option<PreferenceEvent>,
    category: Entity<ComposerInput>,
    key: Entity<ComposerInput>,
    value: Entity<ComposerInput>,
    load_task: Option<Task<()>>,
    mutation_task: Option<Task<()>>,
    _input_subscriptions: Vec<Subscription>,
}

impl HumanPreferencesPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let category = cx.new(|cx| ComposerInput::new("preference", cx).with_single_line());
        let key = cx.new(|cx| ComposerInput::new("e.g. response_length", cx).with_single_line());
        let value = cx.new(|cx| ComposerInput::new("Describe the way you prefer to work", cx));
        let _input_subscriptions = [&category, &key, &value]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event, cx| {
                    if matches!(event, ComposerInputEvent::Edited) {
                        cx.notify();
                    }
                })
            })
            .collect();
        let mut page = Self {
            state,
            scroll: widgets::PageScroll::default(),
            events: Vec::new(),
            loading: false,
            saving: false,
            error: None,
            notice: None,
            form_open: false,
            editing: None,
            category,
            key,
            value,
            load_task: None,
            mutation_task: None,
            _input_subscriptions,
        };
        page.load(cx);
        page
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.loading = false;
            self.error = Some("Company OS is not connected on this device.".into());
            cx.notify();
            return;
        };
        self.loading = true;
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(methods::READ_HUMAN_WORKING_PREFERENCES, json!({}))
                .await;
            this.update(cx, |page, cx| {
                page.loading = false;
                match result {
                    Ok(value) => match serde_json::from_value::<PreferenceSnapshot>(value) {
                        Ok(snapshot) => page.events = snapshot.events,
                        Err(error) => {
                            page.error = Some(
                                format!(
                                    "Company OS returned an invalid preference history: {error}"
                                )
                                .into(),
                            );
                        }
                    },
                    Err(error) => page.error = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn begin_new(&mut self, cx: &mut Context<Self>) {
        self.editing = None;
        self.category
            .update(cx, |input, cx| input.set_text("preference", cx));
        self.key.update(cx, |input, cx| input.set_text("", cx));
        self.value.update(cx, |input, cx| input.set_text("", cx));
        self.form_open = true;
        self.error = None;
        cx.notify();
    }

    fn begin_edit(&mut self, event: PreferenceEvent, cx: &mut Context<Self>) {
        self.category
            .update(cx, |input, cx| input.set_text(event.category.clone(), cx));
        self.key.update(cx, |input, cx| {
            input.set_text(event.preference_key.clone(), cx)
        });
        self.value.update(cx, |input, cx| {
            input.set_text(event.value.clone().unwrap_or_default(), cx)
        });
        self.editing = Some(event);
        self.form_open = true;
        self.error = None;
        cx.notify();
    }

    fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form_open = false;
        self.editing = None;
        self.error = None;
        cx.notify();
    }

    fn save_form(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let category = self.category.read(cx).text().trim().to_owned();
        let key = self.key.read(cx).text().trim().to_owned();
        let value = self.value.read(cx).text().trim().to_owned();
        if !matches!(
            category.as_str(),
            "communication" | "goal" | "frustration" | "preference"
        ) {
            self.error = Some(
                "Choose communication, goal, frustration, or preference as the category.".into(),
            );
            cx.notify();
            return;
        }
        if key.is_empty() || key.len() > 64 || value.is_empty() || value.len() > 2048 {
            self.error = Some("Enter a key and a preference of at most 2,048 characters.".into());
            cx.notify();
            return;
        }
        if !key.bytes().enumerate().all(|(index, byte)| {
            if index == 0 {
                byte.is_ascii_lowercase()
            } else {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
            }
        }) {
            self.error = Some(
                "Keys start with a lowercase letter and use lowercase letters, digits, and underscores.".into(),
            );
            cx.notify();
            return;
        }

        let edit = self.editing.clone();
        if edit
            .as_ref()
            .is_some_and(|event| event.category != category || event.preference_key != key)
        {
            self.error = Some(
                "A correction keeps its category and key. Add a new preference to create another key.".into(),
            );
            cx.notify();
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS is not connected on this device.".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.error = None;
        self.notice = None;
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let base = json!({
                "category": category,
                "preference_key": key,
                "value": value,
                "evidence_ref": "human_assertion",
            });
            let result = if let Some(current) = edit {
                let mut body = base;
                body["action"] = Value::String("correct".into());
                body["predecessor_id"] = Value::String(current.id);
                engine
                    .client()
                    .call(methods::APPEND_HUMAN_WORKING_PREFERENCE, body)
                    .await
                    .map(|_| "Preference updated and reviewed.".to_owned())
                    .map_err(|error| error.to_string())
            } else {
                let mut proposal = base;
                proposal["action"] = Value::String("propose".into());
                match engine
                    .client()
                    .call(methods::APPEND_HUMAN_WORKING_PREFERENCE, proposal)
                    .await
                {
                    Err(error) => Err(error.to_string()),
                    Ok(created) => {
                        let proposal_id = created
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        if let Some(proposal_id) = proposal_id {
                            match engine
                                .client()
                                .call(
                                    methods::APPEND_HUMAN_WORKING_PREFERENCE,
                                    json!({
                                        "category": category,
                                        "preference_key": key,
                                        "action": "approve",
                                        "predecessor_id": proposal_id,
                                    }),
                                )
                                .await
                            {
                                Ok(_) => Ok("Preference saved and approved for your bound tasks.".to_owned()),
                                Err(_) => Ok("Preference proposal saved. Review it below to include it in task context.".to_owned()),
                            }
                        } else {
                            Err("Company OS saved the proposal but returned no event id.".to_owned())
                        }
                    }
                }
            };
            this.update(cx, |page, cx| {
                page.saving = false;
                page.form_open = false;
                page.editing = None;
                match result {
                    Ok(message) => page.notice = Some(message.into()),
                    Err(error) => page.error = Some(error.into()),
                }
                page.load(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn append_review_action(
        &mut self,
        event: PreferenceEvent,
        action: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.saving {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS is not connected on this device.".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.error = None;
        self.notice = None;
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::APPEND_HUMAN_WORKING_PREFERENCE,
                    json!({
                        "category": event.category,
                        "preference_key": event.preference_key,
                        "action": action,
                        "predecessor_id": event.id,
                    }),
                )
                .await;
            this.update(cx, |page, cx| {
                page.saving = false;
                match result {
                    Ok(_) => {
                        page.notice = Some(if action == "approve" {
                            "Preference approved for your bound tasks.".into()
                        } else {
                            "Preference proposal rejected.".into()
                        });
                    }
                    Err(error) => page.error = Some(error.to_string().into()),
                }
                page.load(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn retract(&mut self, event: PreferenceEvent, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Company OS is not connected on this device.".into());
            cx.notify();
            return;
        };
        self.saving = true;
        self.error = None;
        self.notice = None;
        self.mutation_task = Some(cx.spawn(async move |this, cx| {
            let result = engine
                .client()
                .call(
                    methods::APPEND_HUMAN_WORKING_PREFERENCE,
                    json!({
                        "category": event.category,
                        "preference_key": event.preference_key,
                        "action": "retract",
                        "predecessor_id": event.id,
                    }),
                )
                .await;
            this.update(cx, |page, cx| {
                page.saving = false;
                match result {
                    Ok(_) => {
                        page.notice = Some("Preference removed from future task context.".into())
                    }
                    Err(error) => page.error = Some(error.to_string().into()),
                }
                page.load(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn current_preferences(&self) -> Vec<PreferenceEvent> {
        let mut latest: BTreeMap<(String, String), PreferenceEvent> = BTreeMap::new();
        for event in &self.events {
            if matches!(event.action.as_str(), "approve" | "correct" | "retract") {
                let key = (event.category.clone(), event.preference_key.clone());
                if latest
                    .get(&key)
                    .is_none_or(|seen| event.event_seq > seen.event_seq)
                {
                    latest.insert(key, event.clone());
                }
            }
        }
        latest
            .into_values()
            .filter(|event| event.action != "retract")
            .collect()
    }

    fn pending_proposals(&self) -> Vec<PreferenceEvent> {
        let resolved: HashSet<&str> = self
            .events
            .iter()
            .filter(|event| matches!(event.action.as_str(), "approve" | "reject"))
            .filter_map(|event| event.predecessor_id.as_deref())
            .collect();
        self.events
            .iter()
            .filter(|event| event.action == "propose" && !resolved.contains(event.id.as_str()))
            .cloned()
            .collect()
    }

    fn on_scroll_hovered(&mut self, hovered: &bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.scroll.set_list_hovered(*hovered) {
            cx.notify();
        }
    }
}

impl popover::ScrollRailHost for HumanPreferencesPage {
    fn rail_bar(&mut self) -> &mut popover::MenuScrollbarState {
        self.scroll.rail_bar()
    }

    fn rail_scroll(&self) -> Option<gpui::ScrollHandle> {
        self.scroll.rail_scroll()
    }
}

impl Render for HumanPreferencesPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).for_settings_surface();
        let current = self.current_preferences();
        let proposals = self.pending_proposals();
        let count = current.len();
        let mut body = widgets::page_column()
            .child(widgets::page_header(&theme, "Memory & preferences", Some(count)))
            .child(widgets::page_subtitle(
                &theme,
                "Reviewed working preferences for you. They enter task context only when that task is bound to your human membership.",
            ));

        if let Some(error) = self.error.clone() {
            body = body.child(widgets::error_strip(&theme, error).mt(px(16.0)));
        }
        if let Some(notice) = self.notice.clone() {
            body = body.child(
                div()
                    .mt(px(14.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(10.0))
                    .bg(theme.success.opacity(0.08))
                    .text_size(crate::typography::ui_rems(12.0))
                    .text_color(theme.text)
                    .child(notice),
            );
        }

        if self.form_open {
            let category = self.category.clone();
            let key = self.key.clone();
            let value = self.value.clone();
            let submit_label = if self.saving {
                "Saving…"
            } else if self.editing.is_some() {
                "Save correction"
            } else {
                "Save preference"
            };
            let form = widgets::section_card(&theme)
                .mt_0()
                .child(
                    widgets::card_row(&theme, true)
                        .flex_col()
                        .items_stretch()
                        .gap(px(7.0))
                        .child(widgets::row_title(&theme, "Category"))
                        .child(category),
                )
                .child(
                    widgets::card_row(&theme, false)
                        .flex_col()
                        .items_stretch()
                        .gap(px(7.0))
                        .child(widgets::row_title(&theme, "Key"))
                        .child(key),
                )
                .child(
                    widgets::card_row(&theme, false)
                        .flex_col()
                        .items_stretch()
                        .gap(px(7.0))
                        .child(widgets::row_title(&theme, "Preference"))
                        .child(value),
                )
                .child(
                    div()
                        .px(px(12.0))
                        .py(px(10.0))
                        .flex()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            widgets::text_action(&theme, widgets::ActionTone::Quiet, "Cancel")
                                .id("human-preference-cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.close_form(cx))),
                        )
                        .child(
                            widgets::text_action(&theme, widgets::ActionTone::Solid, submit_label)
                                .id("human-preference-save")
                                .when(self.saving, |el| el.opacity(0.55))
                                .on_click(cx.listener(|this, _, _, cx| this.save_form(cx))),
                        ),
                );
            body = body.child(widgets::section(&theme, "Your preference", form).mt(px(20.0)));
        } else if !self.loading {
            let add = widgets::text_action(&theme, widgets::ActionTone::Outlined, "Add preference")
                .id("human-preference-add")
                .on_click(cx.listener(|this, _, _, cx| this.begin_new(cx)));
            body = body.child(div().mt(px(18.0)).flex().justify_end().child(add));
        }

        if self.loading {
            body = body.child(
                widgets::section_label(&theme, "Loading reviewed preferences…").mt(px(22.0)),
            );
        } else if current.is_empty() && proposals.is_empty() {
            body = body.child(
                widgets::section(&theme, "Reviewed preferences", widgets::section_card(&theme)
                    .mt_0()
                    .child(widgets::card_row(&theme, true)
                        .child(widgets::row_title(&theme, "No reviewed preferences yet"))
                        .child(widgets::meta_line(&theme, vec![div()
                            .child(SharedString::from("Add a preference you want Company OS tasks to use. Nothing is inferred or added automatically."))
                            .into_any_element()]))))
                    .mt(px(24.0)),
            );
        } else if !current.is_empty() {
            let rows =
                widgets::section_card(&theme)
                    .mt_0()
                    .children(current.into_iter().enumerate().map(|(index, event)| {
                        let edit = event.clone();
                        let retract = event.clone();
                        let separator = index > 0;
                        let label = format!("{} · {}", event.category, event.preference_key);
                        let value = event.value.clone().unwrap_or_default();
                        widgets::card_row(&theme, !separator)
                            .flex_col()
                            .items_stretch()
                            .gap(px(8.0))
                            .child(widgets::row_title(&theme, label))
                            .child(widgets::meta_line(
                                &theme,
                                vec![div().child(value).into_any_element()],
                            ))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(8.0))
                                    .child(
                                        widgets::text_action(
                                            &theme,
                                            widgets::ActionTone::Quiet,
                                            "Remove",
                                        )
                                        .id(SharedString::from(format!(
                                            "human-preference-remove-{}",
                                            event.id
                                        )))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.retract(retract.clone(), cx)
                                            }),
                                        ),
                                    )
                                    .child(
                                        widgets::text_action(
                                            &theme,
                                            widgets::ActionTone::Outlined,
                                            "Edit",
                                        )
                                        .id(SharedString::from(format!(
                                            "human-preference-edit-{}",
                                            event.id
                                        )))
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.begin_edit(edit.clone(), cx)
                                            }),
                                        ),
                                    ),
                            )
                    }));
            body = body.child(widgets::section(&theme, "Reviewed preferences", rows).mt(px(24.0)));
        }

        if !proposals.is_empty() {
            let rows = widgets::section_card(&theme).mt_0().children(
                proposals.into_iter().enumerate().map(|(index, event)| {
                    let approve = event.clone();
                    let reject = event.clone();
                    let label = format!("{} · {}", event.category, event.preference_key);
                    let value = event.value.clone().unwrap_or_default();
                    widgets::card_row(&theme, index == 0)
                        .flex_col()
                        .items_stretch()
                        .gap(px(8.0))
                        .child(widgets::row_title(&theme, label))
                        .child(widgets::meta_line(
                            &theme,
                            vec![div().child(value).into_any_element()],
                        ))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    widgets::text_action(
                                        &theme,
                                        widgets::ActionTone::Quiet,
                                        "Reject",
                                    )
                                    .id(SharedString::from(format!(
                                        "human-preference-reject-{}",
                                        event.id
                                    )))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.append_review_action(reject.clone(), "reject", cx)
                                        },
                                    )),
                                )
                                .child(
                                    widgets::text_action(
                                        &theme,
                                        widgets::ActionTone::Solid,
                                        "Approve",
                                    )
                                    .id(SharedString::from(format!(
                                        "human-preference-approve-{}",
                                        event.id
                                    )))
                                    .when(self.saving, |el| el.opacity(0.55))
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.append_review_action(
                                                approve.clone(),
                                                "approve",
                                                cx,
                                            )
                                        },
                                    )),
                                ),
                        )
                }),
            );
            body = body.child(widgets::section(&theme, "Pending review", rows).mt(px(24.0)));
        }

        let scrollbar = popover::rail(self, "human-preferences-page-scrollbar", &theme, cx);
        div()
            .id("human-preferences-page-host")
            .relative()
            .size_full()
            .on_hover(cx.listener(Self::on_scroll_hovered))
            .child(
                crate::edge_fade::edge_faded(
                    16.0,
                    true,
                    true,
                    div()
                        .id("human-preferences-page")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll.scroll)
                        .child(body),
                )
                .fade_overflow_y(&self.scroll.scroll),
            )
            .children(scrollbar)
    }
}
