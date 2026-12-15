//! Shared Company OS knowledge. Editing stays in a local draft until the
//! operator reviews the exact text and explicitly submits it.
use super::*;
use crate::composer::{ComposerInput, ComposerInputEvent};
use serde_json::json;
use zeron_rpc::{SharedMemoryEntry, SharedMemorySnapshot};

pub(super) struct MemoryPane {
    state: Entity<AppState>,
    data: Option<SharedMemorySnapshot>,
    selected: Option<String>,
    search: Entity<ComposerInput>,
    draft: Entity<ComposerInput>,
    _inputs: Vec<gpui::Subscription>,
    editing: bool,
    review: Option<String>,
    busy: bool,
    error: Option<&'static str>,
    notice: Option<&'static str>,
    task: Option<Task<()>>,
}

impl MemoryPane {
    pub(super) fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| ComposerInput::new("Search shared memory", cx).with_single_line());
        let draft = cx.new(|cx| ComposerInput::new("Write the corrected text", cx));
        let inputs = [&search, &draft]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event, cx| {
                    if matches!(event, ComposerInputEvent::Edited) {
                        cx.notify();
                    }
                })
            })
            .collect();
        Self {
            state,
            data: None,
            selected: None,
            search,
            draft,
            _inputs: inputs,
            editing: false,
            review: None,
            busy: false,
            error: None,
            notice: None,
            task: None,
        }
    }

    pub(super) fn load(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.editing {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let data = engine
                .client()
                .call(methods::READ_COMPANY_SHARED_MEMORY, json!({}))
                .await
                .ok()
                .and_then(|value| serde_json::from_value::<SharedMemorySnapshot>(value).ok());
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                if data.is_none() {
                    page.error =
                        Some("Couldn’t load shared memory. Check your workspace access and retry.");
                }
                if data.as_ref().map(|d| &d.company_id) != page.data.as_ref().map(|d| &d.company_id)
                {
                    page.selected = None;
                    page.notice = None;
                    page.search.update(cx, |input, cx| input.set_text("", cx));
                }
                page.data = data;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.editing = false;
        self.review = None;
        self.error = None;
        self.draft.update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.editing {
            return;
        }
        let (Some(data), Some(body), Some(id)) = (&self.data, &self.review, &self.selected) else {
            return;
        };
        let Some(entry) = data.entries.iter().find(|e| e.editable && &e.id == id) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.error = Some("Your draft is here. Reconnect before submitting.");
            cx.notify();
            return;
        };
        let request = json!({"id":entry.id,"updatedAt":entry.updated_at,"companyId":data.company_id,"body":body});
        self.error = None;
        self.busy = true;
        self.task=Some(cx.spawn(async move |this,cx|{
            let receipt = engine
                .client()
                .call(methods::CORRECT_COMPANY_SHARED_MEMORY, request)
                .await;
            let _=this.update(cx,|page,cx|{
                page.busy=false;
                page.notice=match receipt.as_ref().ok().and_then(|r|r["status"].as_str()){
                    Some("saved")=>Some("Correction saved to shared memory."),
                    Some("pending")=>Some("Submitted for review. The current entry is unchanged."),
                    _=>None,
                };
                if page.notice.is_some(){
                    page.close_editor(cx);
                    page.load(cx);
                } else {
                    page.error=Some("Correction unconfirmed. Copy your draft, then cancel and refresh to check.");
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn action(
        id: &'static str,
        label: &'static str,
        theme: &Theme,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Context<Self>) + Clone + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let click = act.clone();
        div()
            .id(id)
            .role(gpui::Role::Button)
            .aria_label(label)
            .tab_index(0)
            .px(px(12.))
            .py(px(10.))
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(13.))
            .text_color(theme.accent)
            .hover(|s| s.bg(theme.accent.opacity(0.09)))
            .focus_visible(|s| s.border_1().border_color(theme.accent))
            .on_click(cx.listener(move |page, _, _, cx| click(page, cx)))
            .on_key_down(cx.listener(move |page, e: &gpui::KeyDownEvent, _, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                    cx.stop_propagation();
                    act(page, cx)
                }
            }))
            .child(label)
    }

    fn details(&self, entry: &SharedMemoryEntry, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let original = entry.body.clone();
        let value = self.draft.read(cx).text().trim().to_owned();
        let can_review =
            !value.is_empty() && value != original.trim() && value.chars().count() <= 8192;
        div().px(px(12.)).pb(px(12.)).flex().flex_col().gap(px(10.))
            .text_size(px(13.)).line_height(px(20.)).text_color(t.text)
            .child(original.clone())
            .when_some(entry.author.clone(),|el,author|el.child(div().text_size(px(12.)).text_color(t.text_muted).child(format!("Recorded by {author}"))))
            .when(!entry.editable,|el|el.child(div().text_color(t.text_muted).child(if entry.verified {"Verified record · Read only"} else {"Read-only preview"})))
            .when(self.editing, |el| {
                el.child(div().text_color(t.text_muted).child(if self.review.is_some() {"Proposed replacement"}else{"Correction"}))
                    .child(div().p(px(12.)).rounded(px(8.)).bg(t.surface_card).border_1().border_color(t.border)
                        .map(|el|match &self.review {
                            Some(body)=>el.child(body.clone()),
                            None=>el.child(self.draft.clone()),
                        }))
                    .when(self.review.is_some(),|el|el.child(div().text_color(t.text_muted)
                        .child("Submitting updates this shared entry or sends it for review, depending on your permissions.")))
                    .when(value.chars().count()>8192, |el|el.child("Shorten the correction to 8,192 characters."))
                    .when_some(self.error,|el,error|el.child(div().text_color(t.danger).child(error)))
            })
            .child(div().flex().items_center().flex_wrap().gap(px(8.)).map(|el|{
                if self.busy && self.editing {el.child("Submitting…")}
                else if self.busy || !entry.editable {el}
                else if !self.editing {
                    el.child(Self::action("memory-correct","Correct text",t,cx,move|p,cx|{
                        p.draft.update(cx,|input,cx|input.set_text(original.clone(),cx));
                        p.editing=true;p.notice=None;cx.notify();
                    }))
                } else {
                    el.child(Self::action("memory-cancel","Cancel",t,cx,Self::close_editor))
                        .map(|el|if self.review.is_some(){
                            el.child(Self::action("memory-back","Edit draft",t,cx,|p,cx|{p.review=None;p.error=None;cx.notify();}))
                                .child(Self::action("memory-submit","Submit correction",t,cx,Self::submit))
                        }else if can_review{
                            el.child(Self::action("memory-review","Review correction",t,cx,move|p,cx|{p.review=Some(value.clone());cx.notify();}))
                        }else{el})
                }
            })).into_any_element()
    }
}

impl Render for MemoryPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx).clone();
        let query = self.search.read(cx).text().trim().to_lowercase();
        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_size(px(13.))
            .text_color(t.text_muted);
        if !self.editing {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .bg(t.surface_card)
                            .px(px(12.))
                            .py(px(9.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .child(self.search.clone()),
                    )
                    .when(!self.busy, |el| {
                        el.child(Self::action(
                            "memory-refresh",
                            if self.error.is_some() {
                                "Retry"
                            } else {
                                "Refresh"
                            },
                            &t,
                            cx,
                            Self::load,
                        ))
                    })
                    .when(self.busy && self.data.is_some(), |el| {
                        el.child("Refreshing…")
                    }),
            );
        }
        if let Some(notice) = self.notice {
            list = list.child(notice);
        }
        let Some(data) = &self.data else {
            return if let Some(error) = self.error {
                list.child(error)
            } else {
                list.child(
                    div()
                        .debug_selector(|| "lessons-pending".into())
                        .child("Loading shared memory…"),
                )
            };
        };
        let mut shown = 0;
        for entry in &data.entries {
            let selected = self.selected.as_ref() == Some(&entry.id);
            if self.editing && !selected {
                continue;
            }
            if !self.editing
                && !query.is_empty()
                && ![&entry.title, &entry.source, &entry.body]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query))
            {
                continue;
            }
            shown += 1;
            let id = entry.id.clone();
            let updated = crate::workflow_story::display_time(&entry.updated_at);
            let toggle = move |page: &mut Self, cx: &mut Context<Self>| {
                page.selected = if selected { None } else { Some(id.clone()) };
                page.notice = None;
                cx.notify();
            };
            let click = toggle.clone();
            let row = div()
                .id(SharedString::from(format!("memory-{}", entry.id)))
                .role(gpui::Role::Button)
                .aria_label(format!(
                    "{} {}",
                    if selected { "Collapse" } else { "Inspect" },
                    entry.title
                ))
                .tab_index(0)
                .p(px(12.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|s| s.bg(t.surface_card))
                .focus_visible(|s| s.border_1().border_color(t.accent))
                .on_click(cx.listener(move |page, _, _, cx| click(page, cx)))
                .on_key_down(cx.listener(move |page, e: &gpui::KeyDownEvent, _, cx| {
                    if matches!(e.keystroke.key.as_str(), "enter" | "space" | " ") {
                        cx.stop_propagation();
                        toggle(page, cx)
                    }
                }))
                .child(
                    div()
                        .truncate()
                        .text_color(t.text)
                        .text_size(px(14.))
                        .child(entry.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .mt(px(4.))
                        .text_size(px(12.))
                        .child(format!("{} · {updated}", entry.source)),
                );
            list = list.child(
                div()
                    .border_b_1()
                    .border_color(t.border)
                    .map(|el| {
                        if self.editing {
                            el.child(
                                div()
                                    .p(px(12.))
                                    .text_color(t.text)
                                    .child(entry.title.clone()),
                            )
                        } else {
                            el.child(row)
                        }
                    })
                    .when(selected, |el| el.child(self.details(entry, &t, cx))),
            );
        }
        if shown == 0 {
            list = list.child(if data.entries.is_empty() {
                "No shared memory yet."
            } else {
                "No matching entries in the recent list."
            });
        }
        list
    }
}
