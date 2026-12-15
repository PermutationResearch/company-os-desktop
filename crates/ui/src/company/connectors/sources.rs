use super::*;
use company_os_viewport::{CompanySourceSync, SourceSync};

#[derive(Default)]
pub(super) struct SourceList {
    pub(super) visible: bool,
    pub(super) task: Option<Task<()>>,
    result: Option<Result<CompanySourceSync, ()>>,
}

impl ConnectorsPage {
    // Lazy read. A slow or restricted business data endpoint must never
    // block the account list, OAuth callbacks or the initial workspace.
    pub(super) fn load_sources(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.sources.result = Some(Err(()));
            cx.notify();
            return;
        };
        self.sources.task = Some(cx.spawn(async move |this, cx| {
            let sync = engine
                .client()
                .call(methods::READ_COMPANY_SOURCE_SYNC, serde_json::json!({}))
                .await
                .ok()
                .and_then(|value| serde_json::from_value::<CompanySourceSync>(value).ok());
            let _ = this.update(cx, |page, cx| {
                page.sources.task = None;
                page.sources.result = Some(
                    sync.filter(|sync| {
                        page.projection
                            .as_ref()
                            .is_none_or(|p| p.company_id == sync.company_id)
                    })
                    .ok_or(()),
                );
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_sources(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = ConnectorPalette::new(cx);
        let mut panel = div()
            .id("company-source-sync-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .text_size(px(13.))
            .text_color(p.muted);
        let sync = match &self.sources.result {
            Some(Ok(sync))
                if self
                    .projection
                    .as_ref()
                    .is_none_or(|p| p.company_id == sync.company_id) =>
            {
                sync
            }
            _ if self.sources.task.is_some() => {
                return panel.child("Checking recent imports…").into_any_element();
            }
            _ => {
                return panel
                    .child("Couldn’t check source history. Refresh to try again.")
                    .into_any_element();
            }
        };
        if sync.sources.is_empty() {
            let explanation = if sync.restricted {
                "Import history requires additional access."
            } else {
                "No business data imports recorded."
            };
            panel = panel.child(div().pb(px(12.)).child(explanation));
            let accounts = self.projection.iter().flat_map(|p| &p.accounts);
            return panel
                .children(accounts.map(|account| {
                    div()
                        .py(px(14.))
                        .border_t_1()
                        .border_color(p.border)
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_color(p.ink)
                                .child(format!("{} · Account activity", account_identity(account))),
                        )
                        .child(if connector_account_needs_attention(account) {
                            "Needs attention · Open Accounts to review"
                        } else {
                            "See Accounts for connection details"
                        })
                        .when_some(account.last_success_at.as_deref(), |el, time| {
                            el.child(format!("Last successful access · {}", checked_time(time)))
                        })
                        .when_some(account.last_failure_at.as_deref(), |el, time| {
                            el.child(format!("Last failed access · {}", checked_time(time)))
                        })
                }))
                .into_any_element();
        }
        panel = panel.child(div().pb(px(12.)).child(
            "Recent imports · Successful syncs are shown when confirmed in the last 25 runs.",
        ));
        panel
            .children(sync.sources.iter().map(|source| source_row(source, p)))
            .into_any_element()
    }
}

fn source_row(source: &SourceSync, p: ConnectorPalette) -> AnyElement {
    let when = |time: chrono::DateTime<Utc>| {
        time.with_timezone(&Local)
            .format("%b %-d, %Y · %H:%M")
            .to_string()
    };
    let old = source.mode != "manual"
        && source
            .last_attempt
            .is_some_and(|t| Utc::now() - t > chrono::Duration::days(7));
    let tone = match source.status.as_str() {
        "Failed" => p.red,
        "Partial" | "Paused" => p.amber,
        _ if old => p.amber,
        "Synced" => p.green,
        _ => p.muted,
    };
    let detail = match (source.last_attempt, source.last_success) {
        (Some(t), Some(success)) if t == success => {
            format!("Last successful sync · {}", when(success))
        }
        (Some(t), Some(success)) => format!(
            "Last attempt · {}    Last success · {}",
            when(t),
            when(success)
        ),
        (Some(t), None) => format!("Last attempt · {}", when(t)),
        (None, Some(success)) => format!("Last successful sync · {}", when(success)),
        (None, None) => "No sync time recorded".into(),
    };
    div()
        .py(px(14.))
        .border_t_1()
        .border_color(p.border)
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(10.))
                .justify_between()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_size(px(14.))
                        .text_color(p.ink)
                        .child(source.name.clone()),
                )
                .child(div().text_color(tone).child(format!(
                    "{} · {}{}",
                    source.status,
                    source.mode,
                    if old { " · Over 7 days ago" } else { "" }
                ))),
        )
        .child(detail)
        .into_any_element()
}
