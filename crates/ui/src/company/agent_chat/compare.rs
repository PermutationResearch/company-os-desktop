//! Opt-in, text-only trials live beside the company draft. Responses stay
//! in their normal chat history. Only the preferred model key enters settings.
use super::*;
use crate::{pickers::comparison::Candidate, settings};
use ballot::Vote;

mod ballot;
mod run;

#[derive(Default)]
pub(super) struct Comparison {
    scope: Option<String>,
    open: bool,
    purpose: &'static str,
    picks: Vec<Candidate>,
    running: Option<Task<()>>,
    result: Option<Results>,
    error: Option<&'static str>,
}

struct Results {
    ids: [run::TrialIds; 2],
    shown: [Candidate; 2],
    replies: [Result<String, ()>; 2],
    vote: Option<Vote>,
}

impl Comparison {
    pub(super) fn set_scope(&mut self, scope: Option<&str>) {
        if self.scope.as_deref() != scope {
            *self = Self {
                scope: scope.map(str::to_owned),
                purpose: "Review",
                ..Default::default()
            };
        }
    }

    fn preferred(&self, cx: &gpui::App) -> Option<String> {
        settings::current(cx)
            .comparison_models
            .get(self.scope.as_ref()?)?
            .get(self.purpose)
            .cloned()
    }

    fn select(&mut self, options: &[Candidate], cx: &gpui::App) {
        self.error = None;
        self.picks.clear();
        let pref = self.preferred(cx);
        if let Some(a) = options
            .iter()
            .find(|m| pref.as_deref() == Some(m.key().as_str()))
            .or(options.first())
        {
            self.picks.push(a.clone());
            if let Some(b) = options
                .iter()
                .find(|m| m.provider() != a.provider())
                .or_else(|| options.iter().find(|&m| m != a))
            {
                self.picks.push(b.clone());
            }
        }
    }

    fn toggle(&mut self, item: Candidate) {
        if self.picks.contains(&item) {
            self.picks.retain(|m| m != &item);
        } else {
            if self.picks.len() == 2 {
                self.picks.remove(0);
            }
            self.picks.push(item);
        }
    }
}

type Page = CompanyAgentChatPage;
fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    cx: &Context<Page>,
    act: impl Fn(&mut Page, &mut Context<Page>) + 'static,
) -> AnyElement {
    let theme = Theme::of(cx);
    let id = id.into();
    let label = label.into();
    let click = Rc::new(act);
    let key = click.clone();
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .tab_index(0)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .cursor_pointer()
        .max_w_full()
        .rounded(px(8.))
        .px(px(11.))
        .py(px(8.))
        .border_1()
        .border_color(if active { theme.accent } else { theme.border })
        .text_size(px(13.))
        .text_color(if active { theme.text } else { theme.text_muted })
        .bg(if active {
            theme.element_hover
        } else {
            theme.surface
        })
        .hover(|s| s.bg(theme.element_hover))
        .focus_visible(|s| s.border_color(theme.text))
        .on_click(cx.listener(move |page, _, _, cx| {
            click(page, cx);
            cx.notify();
        }))
        .on_key_down(cx.listener(move |page, event: &gpui::KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                key(page, cx);
                cx.notify();
            }
        }))
        .child(div().min_w_0().truncate().child(label))
        .into_any_element()
}

fn row() -> gpui::Div {
    div().flex().items_center().flex_wrap().gap(px(6.))
}

impl Page {
    fn options(&self, cx: &gpui::App) -> Vec<Candidate> {
        self.composer
            .read(cx)
            .pickers()
            .read(cx)
            .comparison_choices(cx)
    }

    fn start_trial(&mut self, cx: &mut Context<Self>) {
        if self.compare.running.is_some()
            || self.compare.result.is_some()
            || self.compare.scope.is_none()
            || !self.compare.open
        {
            return;
        }
        let [a, b] = self.compare.picks.as_slice() else {
            return;
        };
        let available = self.options(cx);
        if a == b || !available.contains(a) || !available.contains(b) {
            self.compare.error = Some("A model changed availability. Choose two ready models.");
            return;
        }
        let composer = self.composer.read(cx);
        let prompt = composer.input.read(cx).text().trim().to_owned();
        if prompt.is_empty()
            || !composer.staged().is_empty()
            || !composer.staged_appshots().is_empty()
        {
            self.compare.error = Some("Use a text-only draft to compare responses.");
            return;
        }
        let Some(engine) = composer.state.read(cx).engine().cloned() else {
            self.compare.error = Some("Waiting for Company OS. Your draft is still here.");
            return;
        };
        let mut shown = [a.clone(), b.clone()];
        if uuid::Uuid::new_v4().as_bytes()[0] & 1 == 1 {
            shown.swap(0, 1);
        }
        self.compare.error = None;
        self.compare.running = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let ids = [run::TrialIds::new(), run::TrialIds::new()];
            let (first, second) = futures::join!(
                run::trial(&engine, &executor, &ids[0], &shown[0], &prompt),
                run::trial(&engine, &executor, &ids[1], &shown[1], &prompt),
            );
            let _ = this.update(cx, |page, cx| {
                page.compare.result = Some(Results {
                    shown,
                    ids,
                    replies: [first, second],
                    vote: None,
                });
                page.compare.running = None;
                cx.notify();
            });
        }));
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        if self.compare.running.is_some() {
            return;
        }
        let Some(mut result) = self.compare.result.take() else {
            return;
        };
        let Some(engine) = self.composer.read(cx).state.read(cx).engine().cloned() else {
            self.compare.result = Some(result);
            self.compare.error = Some("Waiting for Company OS. Check again shortly.");
            return;
        };
        self.compare.error = None;
        self.compare.running = Some(cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let refresh = async |i: usize| {
                if result.replies[i].is_ok() {
                    return result.replies[i].clone();
                }
                run::recheck(&engine, &executor, &result.ids[i]).await
            };
            let (first, second) = futures::join!(refresh(0), refresh(1));
            result.replies = [first, second];
            let _ = this.update(cx, |page, cx| {
                page.compare.result = Some(result);
                page.compare.running = None;
                cx.notify();
            });
        }));
    }

    fn vote(&mut self, vote: Vote, cx: &mut Context<Self>) {
        let Some(scope) = self.compare.scope.clone() else {
            return;
        };
        let Some(result) = &mut self.compare.result else {
            return;
        };
        if result.vote.is_some() || result.replies.iter().any(Result::is_err) {
            return;
        }
        result.vote = Some(vote);
        if let Some(winner) = vote.winner(&result.shown) {
            settings::update(settings::SavePolicy::Immediate, cx, |prefs| {
                prefs
                    .comparison_models
                    .entry(scope)
                    .or_default()
                    .insert(self.compare.purpose.into(), winner.key());
            });
        }
    }

    fn use_model(&mut self, model: &Candidate, cx: &mut Context<Self>) {
        let picker = self.composer.read(cx).pickers().clone();
        if picker.update(cx, |picker, cx| picker.apply_comparison(model, cx)) {
            self.compare.open = false;
            self.compare.result = None;
        } else {
            self.compare.error = Some("This model is unavailable. Choose another ready model.");
        }
    }

    fn ballot(&self, result: &Results, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let valid = result.replies.iter().all(Result::is_ok);
        let reveal = result.vote.is_some();
        let mut body = div().flex().flex_col().gap(px(12.));
        for (i, reply) in result.replies.iter().enumerate() {
            let letter = ["A", "B"][i];
            let model = result.shown[i].clone();
            let name = if reveal {
                format!("{letter} · {}", model.label)
            } else {
                format!("Response {letter}")
            };
            body = body.child(div().flex().flex_col().gap(px(6.))
                .child(div().text_color(theme.text_muted).child(name))
                .child(div().id(("compare-answer",i)).max_h(px(220.)).overflow_y_scroll()
                    .text_color(theme.text).child(reply.as_deref().unwrap_or("No complete response yet. You can also check this chat in History.").to_owned())));
        }
        if !valid {
            body = body.child(button(
                "compare-check",
                "Check again without resending",
                false,
                cx,
                |page, cx| page.recheck(cx),
            ));
        } else if !reveal {
            body = body
                .child(format!(
                    "Choose a preferred model for {} on this device.",
                    self.compare.purpose.to_lowercase()
                ))
                .child(
                    row().children(
                        [
                            ("A", Vote::First),
                            ("B", Vote::Second),
                            ("Tie", Vote::Tie),
                            ("Neither", Vote::Neither),
                        ]
                        .into_iter()
                        .map(|(label, vote)| {
                            button(
                                format!("compare-vote-{label}"),
                                label,
                                false,
                                cx,
                                move |p, cx| p.vote(vote, cx),
                            )
                        }),
                    ),
                );
        } else if let Some(vote) = result.vote {
            if let Some(model) = vote.winner(&result.shown).cloned() {
                body = body.child(button(
                    "compare-apply",
                    format!("Use {} for this draft", model.label),
                    true,
                    cx,
                    move |p, cx| p.use_model(&model, cx),
                ));
            } else {
                body = body.child("Your preference is unchanged.");
            }
        }
        body.into_any_element()
    }

    pub(super) fn comparison(&self, theme: &Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let c = &self.compare;
        c.scope.as_ref()?;
        if !c.open {
            if self
                .composer
                .read(cx)
                .input
                .read(cx)
                .text()
                .trim()
                .is_empty()
                && c.running.is_none()
                && c.result.is_none()
            {
                return None;
            }
            let label = if c.running.is_some() {
                "Comparing…"
            } else if c.result.is_some() {
                "See comparison"
            } else {
                "Compare models"
            };
            return Some(
                row()
                    .justify_center()
                    .child(button("compare-open", label, false, cx, |page, cx| {
                        page.compare.open = true;
                        if page.compare.running.is_none() && page.compare.result.is_none() {
                            page.compare.select(&page.options(cx), cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(10.))
            .p(px(12.))
            .rounded(px(12.))
            .text_color(theme.text_muted)
            .text_size(px(13.))
            .line_height(px(19.))
            .border_1()
            .border_color(theme.border)
            .child(
                row()
                    .justify_between()
                    .child(div().text_color(theme.text).child("Blind comparison"))
                    .child(button(
                        "compare-close",
                        if c.running.is_some() { "Hide" } else { "Done" },
                        false,
                        cx,
                        |page, _| {
                            page.compare.open = false;
                            page.compare.result = None;
                        },
                    )),
            );
        if c.running.is_some() {
            body =
                body.child("Waiting for both replies. You can keep working while the chats run.");
        } else if let Some(result) = &c.result {
            body = body.child(self.ballot(result, theme, cx));
        } else {
            let options = self.options(cx);
            let pref = c.preferred(cx);
            body = body.child(row().children(["Review", "Draft", "Plan"].into_iter().map(
                |purpose| {
                    button(
                        format!("compare-kind-{purpose}"),
                        purpose,
                        c.purpose == purpose,
                        cx,
                        move |p, cx| {
                            p.compare.purpose = purpose;
                            p.compare.select(&p.options(cx), cx);
                        },
                    )
                },
            )));
            if let Some(model) = options
                .iter()
                .find(|m| pref.as_ref() == Some(&m.key()))
                .cloned()
            {
                body = body.child(button(
                    "compare-preferred",
                    format!("Use preferred · {}", model.label),
                    false,
                    cx,
                    move |p, cx| p.use_model(&model, cx),
                ));
            }
            if options.len() < 2 {
                body = body.child("Choose a local device with two ready models. Open the model picker to refresh.");
            } else {
                body = body.child(
                    div()
                        .id("comparison-choices")
                        .max_h(px(132.))
                        .overflow_y_scroll()
                        .child(
                            row().children(options.into_iter().enumerate().map(|(i, m)| {
                                let selected = c.picks.contains(&m);
                                let label = if selected {
                                    format!("✓ {}", m.label)
                                } else {
                                    m.label.clone()
                                };
                                button(
                                    format!("compare-model-{i}"),
                                    label,
                                    selected,
                                    cx,
                                    move |p, _| p.compare.toggle(m.clone()),
                                )
                            })),
                        ),
                );
                if let [a, b] = c.picks.as_slice() {
                    body = body.child(format!("Send the draft text to {} and {} in two new chats. Both may incur charges. Attachments are excluded.",a.label,b.label))
                        .child(button("compare-submit","Send to both",true,cx,|p,cx|p.start_trial(cx)));
                }
            }
        }
        Some(
            body.children(
                c.error
                    .map(|reason| div().text_color(theme.danger).child(reason)),
            )
            .into_any_element(),
        )
    }
}
