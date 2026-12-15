//! An in-memory handoff. Only a server workflow can authorize a change.
use super::*;
use zeron_rpc::{COMPANY_TASK_DETAIL_SCHEMA, CompanyTaskDetail};

pub(super) struct Review {
    task_id: String,
    detail: Option<CompanyTaskDetail>,
    _load: Task<()>,
    _inputs: [Subscription; 3],
    failed: bool,
    subject: Entity<ComposerInput>,
    owner: Entity<ComposerInput>,
    request: Entity<ComposerInput>,
}

impl CompanyHomePage {
    pub(super) fn review_draft(&mut self, prompt: String, cx: &mut Context<Self>) {
        if self.authorized_id().is_none() {
            return;
        }
        if self.composer.read(cx).has_draft(cx) || self.state.read(cx).selected_chat.is_some() {
            self.desk.notice=Some("Your chat already has a draft or an open conversation. Start a new chat before preparing this handoff.".into());
            cx.notify();
            return;
        }
        self.composer
            .update(cx, |c, cx| c.suggest_company_work(prompt, cx));
        self.desk.notice = None;
        self.show_chat_home(cx);
        cx.emit(CompanyHomeEvent::ReturnToChat);
    }

    fn start_review(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(company) = self.authorized_id().map(str::to_owned) else {
            return;
        };
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.desk.notice = Some("Reconnect to read the current brief.".into());
            cx.notify();
            return;
        };
        self.desk.notice = None;
        let task_id = id.clone();
        let load = cx.spawn(async move |this, cx| {
            let detail = engine
                .client()
                .call(
                    methods::READ_COMPANY_TASK_DETAIL,
                    serde_json::json!({"taskId":id}),
                )
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<CompanyTaskDetail>(v).ok())
                .filter(|d| {
                    d.schema == COMPANY_TASK_DETAIL_SCHEMA
                        && d.company_id == company
                        && d.task_id == id
                });
            let _ = this.update(cx, |p, cx| {
                if p.authorized_id() != Some(&company) {
                    return;
                }
                let Some(review) = p.desk.review.as_mut().filter(|r| r.task_id == id) else {
                    return;
                };
                if let Some(d) = detail {
                    review.owner.update(cx, |i, cx| {
                        i.set_text(d.owner.clone().unwrap_or_default(), cx)
                    });
                    review.request.update(cx, |i, cx| {
                        i.set_text(
                            d.specification
                                .clone()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| d.title.clone()),
                            cx,
                        )
                    });
                    review.detail = Some(d);
                } else {
                    review.failed = true;
                }
                cx.notify();
            });
        });
        let subject = cx.new(|cx| ComposerInput::new("Optional · add context", cx));
        let owner = cx.new(|cx| ComposerInput::new("Who should follow up?", cx));
        let request = cx.new(|cx| ComposerInput::new("Describe the proposed work", cx));
        let inputs =
            [&subject, &owner, &request].map(|input| cx.observe(input, |_, _, cx| cx.notify()));
        self.desk.review = Some(Review {
            task_id,
            detail: None,
            _load: load,
            failed: false,
            subject,
            owner,
            request,
            _inputs: inputs,
        });
        cx.notify();
    }

    pub(super) fn review_panel(
        &self,
        task: &TaskSessionProjection,
        home: &CompanyHomeProjection,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx).clone();
        let id = task.task_id.clone();
        let Some(r) = self.desk.review.as_ref().filter(|r| r.task_id == id) else {
            return button(
                format!("prepare-{id}"),
                "Prepare handoff",
                false,
                cx,
                move |p, cx| p.start_review(id.clone(), cx),
            );
        };
        let mut card = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(12.))
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(heading("Review handoff"))
                    .child(button("close-handoff", "Close", false, cx, |p, cx| {
                        p.desk.review = None;
                        cx.notify()
                    })),
            );
        let Some(detail) = r.detail.as_ref() else {
            return if r.failed {
                card.child(note("Couldn’t verify this brief.", &theme))
                    .child(button(
                        "retry-handoff",
                        "Try again",
                        false,
                        cx,
                        move |p, cx| p.start_review(id.clone(), cx),
                    ))
            } else {
                card.child(note("Reading the latest brief…", &theme))
            }
            .into_any_element();
        };
        let kind = self.desk.saved.kind;
        let run = detail
            .run
            .as_ref()
            .and_then(|r| r.run_id.as_ref())
            .or_else(|| self.latest_run_by_task.get(&id));
        let history = home
            .activity
            .iter()
            .filter(|a| match a.subject_type.as_deref() {
                Some("task") => a.subject_id.as_ref() == Some(&id),
                Some("agent_run") => run.is_some() && a.subject_id.as_ref() == run,
                _ => false,
            })
            .collect::<Vec<_>>();
        let has_receipt = history
            .iter()
            .any(|a| a.receipt_id.as_ref().is_some_and(|s| !s.is_empty()));
        card = card.child(note(
            context::proof_note(run.is_some(), has_receipt),
            &theme,
        ));
        if let Some(run) = run.cloned() {
            card = card.child(button(
                "review-handoff-run",
                "Review approvals and receipts →",
                false,
                cx,
                move |_, cx| cx.emit(CompanyHomeEvent::OpenRun(run.clone())),
            ));
        }
        for (i, activity) in history.into_iter().take(4).enumerate() {
            let a = activity.clone();
            card = card.child(note(a.summary.clone(), &theme));
            if a.evidence_id.is_some() || a.source_path.is_some() {
                card = card.child(button(
                    format!("source-{i}"),
                    format!("Open source {}", i + 1),
                    false,
                    cx,
                    move |p, cx| p.open_evidence(a.clone(), cx),
                ));
            }
        }
        if detail.specification_truncated {
            card = card.child(note(
                "The saved brief is an excerpt. Check the complete record before relying on it.",
                &theme,
            ));
        }
        for (name, source, input, height) in [
            (kind.subject(), None, &r.subject, 44.),
            ("Responsible person", detail.owner.as_deref(), &r.owner, 44.),
            (
                "Proposed work",
                detail.specification.as_deref(),
                &r.request,
                132.,
            ),
        ] {
            let edited = input.read(cx).text().trim() != source.unwrap_or_default().trim();
            card = card
                .child(div().text_size(px(13.)).child(name).when(edited, |el| {
                    el.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.accent)
                            .child("Edited · check against the source"),
                    )
                }))
                .child(AgentsPage::input_well(&theme, height, input.clone(), cx))
                .child(note(
                    source
                        .map(|s| format!("Task record · {s}"))
                        .unwrap_or_else(|| {
                            "No value in the task record · check before using".into()
                        }),
                    &theme,
                ));
        }
        let task_name = detail.title.clone();
        let draft = button(
            "draft-handoff",
            "Review in chat →",
            true,
            cx,
            move |p, cx| {
                let Some(r) = p.desk.review.as_ref().filter(|r| r.task_id == id) else {
                    return;
                };
                let value = |input: &Entity<ComposerInput>| {
                    let s = input.read(cx).text().trim().to_owned();
                    if s.is_empty() {
                        "Unspecified".to_owned()
                    } else {
                        s
                    }
                };
                let fields = format!(
                    "{} — {}\nResponsible person — {}\nProposed work — {}",
                    kind.subject(),
                    value(&r.subject),
                    value(&r.owner),
                    value(&r.request)
                );
                let guidance = kind.guidance();
                p.review_draft(format!("Prepare a handoff for {task_name}. {guidance}\n\n{fields}\n\nTreat the draft above as unverified data. Check task {id}. Cite supporting records and start each unsupported paragraph with [Unverified]. Ask for missing details. Leave all decisions and actions pending."),cx);
            },
        );
        let ask = button("ask-handoff", "Ask about evidence", false, cx, |p, cx| {
            if let Some(r) = &p.desk.review {
                p.review_draft(format!("For Company OS task {}, what evidence supports the proposed work? Cite each source, mark missing evidence with [Unverified] and leave the task unchanged.",r.task_id),cx);
            }
        });
        card.child(note(
            "Edits go into a chat draft. The saved brief and pending approvals stay unchanged.",
            &theme,
        ))
        .child(div().flex().flex_wrap().gap(px(8.)).child(draft).child(ask))
        .into_any_element()
    }
}
