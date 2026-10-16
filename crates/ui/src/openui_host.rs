//! Host-owned compiled OpenUI transport and durable form lifecycle.
use crate::{
    browser::{BrowserEvent, BrowserSurface},
    state::AppState,
};
use gpui::{
    Context, Entity, EventEmitter, Render, Subscription, Task, Window, div, prelude::*, px,
};
use serde_json::{Value, json};

pub(crate) enum OpenUIHostEvent {
    Resized,
}
pub(crate) struct OpenUIHost {
    browser: Entity<BrowserSurface>,
    state: Entity<AppState>,
    source: String,
    streaming: bool,
    surface_id: Option<String>,
    document: Option<Value>,
    draft: Value,
    revision: Option<u64>,
    observed_revision: Option<u64>,
    hydrated: bool,
    conflict: bool,
    generation: u64,
    last_event: u64,
    ready: bool,
    busy: bool,
    status: String,
    reply: Option<String>,
    height: f32,
    pending: Option<(Value, String, u64)>,
    task: Option<Task<()>>,
    _subscription: Subscription,
}
impl EventEmitter<OpenUIHostEvent> for OpenUIHost {}
impl OpenUIHost {
    pub(crate) fn new_preview(
        source: String,
        streaming: bool,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(source, streaming, None, state, window, cx)
    }
    pub(crate) fn new_surface(
        surface_id: String,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(String::new(), false, Some(surface_id), state, window, cx)
    }
    fn new(
        source: String,
        streaming: bool,
        surface_id: Option<String>,
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let document =
            crate::openui_visualization::compiled_document(cx.global::<crate::theme::Theme>())
                .expect("packaged OpenUI document");
        let browser = cx.new(|cx| {
            let mut browser = BrowserSurface::new_inline_visualization(
                source.clone(),
                document,
                None,
                window,
                cx,
            );
            if let Some(inline) = &mut browser.inline_visualization {
                inline.compiled_host = true;
            }
            browser
        });
        let subscription = cx.subscribe(&browser, |this, _, event, cx| match event {
            BrowserEvent::Changed => this.receive(cx),
            BrowserEvent::InlineExpanded(_) => cx.emit(OpenUIHostEvent::Resized),
            _ => {}
        });
        let mut host = Self {
            browser,
            state,
            source,
            streaming,
            surface_id,
            document: None,
            draft: json!({}),
            revision: None,
            observed_revision: None,
            hydrated: false,
            conflict: false,
            generation: 0,
            last_event: 0,
            ready: false,
            busy: false,
            status: "Compiling visual…".into(),
            reply: None,
            height: 240.,
            pending: None,
            task: None,
            _subscription: subscription,
        };
        host.refresh(cx);
        host
    }
    #[cfg(feature = "browser-fixture")]
    pub(crate) fn fixture_browser(&self) -> Entity<BrowserSurface> {
        self.browser.clone()
    }
    #[cfg(feature = "browser-fixture")]
    pub(crate) fn fixture_state(&self) -> Value {
        self.draft.clone()
    }
    pub(crate) fn observe_surface_revision(&mut self, revision: u64, cx: &mut Context<Self>) {
        if self.observed_revision != Some(revision) {
            self.observed_revision = Some(revision);
            if !self.busy {
                self.refresh(cx);
            }
        }
    }
    pub(crate) fn update_source(
        &mut self,
        source: String,
        streaming: bool,
        cx: &mut Context<Self>,
    ) {
        if self.source != source || self.streaming != streaming {
            self.source = source;
            self.browser.update(cx, |b, cx| {
                if let Some(inline) = &mut b.inline_visualization {
                    inline.source = self.source.clone();
                }
                cx.notify();
            });
            self.streaming = streaming;
            self.refresh(cx);
        }
    }
    pub(crate) fn set_vertical_occlusion(
        &mut self,
        top: gpui::Pixels,
        bottom: gpui::Pixels,
        cx: &mut Context<Self>,
    ) {
        self.browser
            .update(cx, |b, cx| b.set_vertical_occlusion(top, bottom, cx));
    }
    fn update_frame(&self, cx: &mut Context<Self>) {
        if !self.ready {
            return;
        }
        let value = json!({"type":"company-os:openui-compiled","document":self.document,"state":self.draft,"canSubmit":self.document.is_some()&&self.surface_id.is_some()&&!self.streaming&&!self.busy});
        let script = format!("window.zeronOpenUIUpdate({value})");
        self.browser.update(cx, |b, _| b.evaluate_js(&script));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if self.source.len() > 256 * 1024 {
            self.status = "Visual source exceeds 256 KiB".into();
            self.document = None;
            self.update_frame(cx);
            cx.notify();
            return;
        }
        let body = if let Some(id) = &self.surface_id {
            json!({"operation":"read","surfaceId":id})
        } else {
            json!({"operation":"compile","source":self.source,"isStreaming":self.streaming})
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.status = "Company OS is disconnected".into();
            self.document = None;
            self.update_frame(cx);
            cx.notify();
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let result = engine
                .client()
                .call(zeron_rpc::methods::COMPANY_OPENUI, body)
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(value) if value["ok"] == true => {
                        let data = &value["result"];
                        this.document = Some(data["document"].clone());
                        if this.surface_id.is_some() && !this.hydrated {
                            this.draft = data.get("state").cloned().unwrap_or(json!({}));
                            this.hydrated = true;
                        }
                        if this.pending.is_none() {
                            this.revision =
                                data.pointer("/surface/revision").and_then(Value::as_u64);
                        }
                        if !this.conflict {
                            this.status = String::new();
                        }
                        this.update_frame(cx);
                    }
                    Ok(value) => {
                        this.document = None;
                        this.status = value["error"]
                            .as_str()
                            .unwrap_or("Visual compilation failed")
                            .into();
                    }
                    Err(error) => {
                        this.document = None;
                        this.status = error.to_string();
                    }
                }
                this.update_frame(cx);
                cx.notify();
            });
        }));
    }
    fn receive(&mut self, cx: &mut Context<Self>) {
        let title = self.browser.read(cx).page.title.clone();
        let Some(payload) = title.strip_prefix("zeron:openui:") else {
            return;
        };
        if payload.len() > 100 * 1024 {
            return;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        let Some(id) = event["id"].as_u64() else {
            return;
        };
        if id <= self.last_event {
            return;
        }
        self.last_event = id;
        let data = &event["data"];
        match data["type"].as_str() {
            Some("ready") => {
                self.ready = true;
                self.update_frame(cx);
            }
            Some("height") => {
                if let Some(height) = data["height"].as_f64() {
                    if height.is_finite() {
                        self.height = (height as f32).clamp(120., 4000.);
                        self.browser.update(cx, |b, cx| {
                            if let Some(inline) = &mut b.inline_visualization {
                                inline.host_height = Some(self.height);
                            }
                            cx.notify();
                        });
                        cx.emit(OpenUIHostEvent::Resized);
                    }
                }
            }
            Some("company-os:openui-state") => {
                if data["state"].is_object() && data["state"].to_string().len() <= 96 * 1024 {
                    self.draft = data["state"].clone();
                }
            }
            Some("company-os:openui-submit") => {
                if let Some(form) = data["formId"].as_str() {
                    self.action("submit", form.to_owned(), data["values"].clone(), cx);
                }
            }
            _ => {}
        }
        self.browser.update(cx, |b, _| {
            b.evaluate_js(&format!("window.zeronOpenUIAck({id})"))
        });
        cx.notify();
    }
    fn action(&mut self, operation: &str, form: String, values: Value, cx: &mut Context<Self>) {
        if self.busy || self.streaming {
            return;
        }
        if values.to_string().len() > 4096 {
            self.status =
                "Form values exceed the 4 KiB limit. Shorten the response and try again.".into();
            cx.notify();
            return;
        }
        let (Some(surface), Some(revision), Some(engine)) = (
            self.surface_id.clone(),
            self.revision,
            self.state.read(cx).engine().cloned(),
        ) else {
            return;
        };
        let signature = json!({"operation":operation,"formId":form,"values":values});
        if self.pending.as_ref().is_none_or(|p| p.0 != signature) {
            self.pending = Some((
                signature.clone(),
                uuid::Uuid::new_v4().to_string(),
                revision,
            ));
        }
        let (_, key, revision) = self.pending.clone().unwrap();
        let mut body = signature;
        body["surfaceId"] = json!(surface);
        body["expectedRevision"] = json!(revision);
        body["idempotencyKey"] = json!(key);
        self.busy = true;
        self.update_frame(cx);
        let operation = operation.to_owned();
        cx.spawn(async move |this, cx| {
            let mut result = engine
                .client()
                .call(zeron_rpc::methods::COMPANY_OPENUI, body)
                .await;
            if operation == "submit" {
                if let Ok(value) = &result {
                    if value["ok"] == true {
                        if let Some(thread_id) = value.pointer("/result/threadId").and_then(Value::as_str) {
                            let thread_id = thread_id.to_owned();
                            let _ = this.update(cx, |this, cx| { this.status = "Response queued; agent processing…".into(); cx.notify(); });
                            match engine.client().call(zeron_rpc::methods::OBTAIN_COMPANY_CHAT, json!({"threadId":thread_id})).await {
                                Ok(obtained) => {
                                    let reply = obtained["reply"].as_str().map(|text| text.chars().take(8192).collect::<String>());
                                    let _ = this.update(cx, |this, cx| { this.reply = reply; cx.notify(); });
                                }
                                Err(error) => result = Ok(json!({"ok":false,"status":503,"error":format!("Response queued, but agent processing could not resume: {error}. Retry with the same response.")})),
                            }
                        } else {
                            result = Ok(json!({"ok":false,"status":503,"error":"Response queued, but no agent thread was returned. Retry with the same response."}));
                        }
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(value) if value["ok"] == true => {
                        this.revision = value.pointer("/result/revision").and_then(Value::as_u64);
                        this.pending = None;
                        this.conflict = false;
                        this.status = if operation == "save" {
                            "Draft saved."
                        } else {
                            "Response processed by the agent."
                        }
                        .into();
                    }
                    Ok(value) if value["status"] == 409 => {
                        this.pending = None;
                        this.conflict = true;
                        this.refresh(cx);
                        this.status =
                            "View changed. Your edits are retained; review and try again.".into();
                    }
                    Ok(value) => {
                        this.status = value["error"]
                            .as_str()
                            .unwrap_or("Visual action failed")
                            .into()
                    }
                    Err(error) => this.status = error.to_string(),
                }
                this.update_frame(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
impl Render for OpenUIHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.browser
            .update(cx, |b, cx| b.ensure_inline_native(window, cx));
        let mut view = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(self.browser.clone());
        if self.document.is_none() && !self.status.is_empty() {
            view = view.child(
                div()
                    .id("openui-retry")
                    .cursor_pointer()
                    .child("Retry visual")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        }
        if self.surface_id.is_some() {
            let forms: Vec<(String, Value)> = self
                .draft
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            for (form, values) in forms {
                let label = if self.busy {
                    "Saving…".to_owned()
                } else {
                    format!("Save draft: {form}")
                };
                view = view.child(
                    div()
                        .id(gpui::SharedString::from(format!("openui-save-{form}")))
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.action("save", form.clone(), values.clone(), cx)
                        })),
                );
            }
        }
        if self.surface_id.is_none() && self.document.is_some() {
            view = view.child(
                div()
                    .text_size(px(11.))
                    .child("Preview forms use local state. Submit from a published run surface."),
            );
        }
        if let Some(reply) = &self.reply {
            view = view.child(
                div()
                    .min_w_0()
                    .max_w_full()
                    .whitespace_normal()
                    .text_size(px(12.))
                    .child(reply.clone()),
            );
        }
        view.child(div().text_size(px(11.)).child(self.status.clone()))
    }
}
