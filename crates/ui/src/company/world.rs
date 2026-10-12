//! Native operator controls; Company OS owns admission, budgets and undo eligibility.
use super::*;
use serde_json::{Value, json};
use zeron_rpc::methods;

pub(super) struct WorldControls {
    state: Entity<AppState>,
    agents: Vec<CompanyAgentProjection>,
    snapshot: Option<Value>,
    inputs: Vec<Entity<ComposerInput>>,
    selected_agent: Option<(String, String)>,
    selected_definition: Option<(String, String)>,
    armed: Option<Value>,
    busy: bool,
    message: Option<String>,
    request: Option<Task<()>>,
}
impl WorldControls {
    pub(super) fn new(
        state: Entity<AppState>,
        agents: Vec<CompanyAgentProjection>,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = [
            "Key prefix (e.g. sales/)",
            "Duration in seconds (up to 86400)",
            "Call budget",
            "Write budget",
        ]
        .into_iter()
        .map(|label| cx.new(|cx| ComposerInput::new(label, cx).with_single_line()))
        .collect();
        Self {
            state,
            agents,
            snapshot: None,
            inputs,
            selected_agent: None,
            selected_definition: None,
            armed: None,
            busy: false,
            message: None,
            request: None,
        }
    }
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.perform(None, cx);
    }
    fn perform(&mut self, action: Option<Value>, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(engine) = self.state.read(cx).engine().cloned() else {
            self.message = Some("Connect to Company OS to review world permissions.".into());
            cx.notify();
            return;
        };
        self.busy = true;
        self.armed = None;
        cx.notify();
        self.request = Some(cx.spawn(async move |this, cx| {
            let client = engine.client();
            let result = async {
                let receipt = match action {
                    Some(action) => Some(
                        client
                            .call(methods::MUTATE_COMPANY_WORLD, action)
                            .await
                            .map_err(|e| e.to_string())?,
                    ),
                    None => None,
                };
                let snapshot = client
                    .call(methods::READ_COMPANY_WORLD, json!({}))
                    .await
                    .map_err(|e| match receipt.as_ref() {
                        Some(r) if r["ok"]==true => format!("Company OS recorded the decision, but refresh failed: {e}. Refresh to inspect the new state."),
                        Some(r)=>format!("{}: {}. Refresh failed: {e}",r["receipt"]["code"].as_str().unwrap_or("refused"),r["receipt"]["error"].as_str().unwrap_or("Company OS refused this operation")),
                        None=>e.to_string(),
                    })?;
                if snapshot["schema"] != "hsm.company_os.world_controls.v1" {
                    return Err("Update Company OS to use world controls.".into());
                }
                Ok::<_, String>((snapshot, receipt))
            }
            .await;
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok((snapshot, receipt)) => {
                        page.snapshot = Some(snapshot);
                        page.message = receipt.as_ref().map(|r| {
                            if r["ok"] == true {
                                "Company OS recorded the decision.".into()
                            } else {
                                format!(
                                    "{}: {}",
                                    r["receipt"]["code"].as_str().unwrap_or("refused"),
                                    r["receipt"]["error"]
                                        .as_str()
                                        .unwrap_or("Company OS refused this operation")
                                )
                            }
                        });
                        if receipt.as_ref().is_some_and(|r|r["receipt"]["code"]=="world_grant_review_stale") {page.selected_definition=None; page.message=Some("Definitions changed while you reviewed this grant. Review the refreshed definitions and choose again.".into());}
                    }
                    Err(error) => page.message = Some(error),
                }
                cx.notify();
            });
        }));
    }
    fn arm(&mut self, action: Value, cx: &mut Context<Self>) {
        if !self.busy {
            self.armed = Some(action);
            cx.notify();
        }
    }
    fn issue(&mut self, cx: &mut Context<Self>) {
        let Some((agent_id, _)) = &self.selected_agent else {
            self.message = Some("Select a bot first.".into());
            cx.notify();
            return;
        };
        let Some((name, _version_id)) = &self.selected_definition else {
            self.message = Some("Select an accepted write definition first.".into());
            cx.notify();
            return;
        };
        let values: Vec<_> = self
            .inputs
            .iter()
            .map(|input| input.read(cx).text().trim().to_owned())
            .collect();
        let numbers: Result<Vec<i64>, _> = values[1..].iter().map(|value| value.parse()).collect();
        match numbers {Ok(n)=>self.arm(json!({"action":"issue_grant","agent_id":agent_id,"name":name,"key_prefix":values[0],"ttl_seconds":n[0],"call_budget":n[1],"write_budget":n[2],"expected_snapshot":self.snapshot.as_ref().map(|s|s["snapshot"].clone()).unwrap_or_default()}),cx),Err(_)=>{self.message=Some("Enter whole numbers for duration and budgets.".into());cx.notify();}}
    }
    fn review_description(&self, action: &Value) -> String {
        match action["action"].as_str().unwrap_or("") {
            "issue_grant" => format!(
                "Allow {} to call {} and write under {} for {} seconds, with at most {} calls and {} key writes. This grant binds every accepted definition version: {}",
                self.selected_agent
                    .as_ref()
                    .map(|(_, name)| name.as_str())
                    .unwrap_or("this bot"),
                action["name"],
                action["key_prefix"],
                action["ttl_seconds"],
                action["call_budget"],
                action["write_budget"],
                action["expected_snapshot"]
            ),
            "definition" => format!(
                "{} definition version {}. Review its source, examples and check results above.",
                action["decision"], action["version_id"]
            ),
            "revoke_grant" => format!(
                "Revoke standing grant {}. Future calls must obtain other valid authority.",
                action["grant_id"]
            ),
            "undo" => format!(
                "Restore the prior state of call {}. Company OS refuses if its written keys changed or undo exceeds capacity.",
                action["event_id"]
            ),
            "native_approval" => format!(
                "{} native action request {}. Review its targets, command, egress and required authority. Approval permits the matching pending action.",
                action["decision"], action["approval_request_id"]
            ),
            "approval" => format!(
                "{} this exact pending call, identified by {}. Review its arguments and write keys below. Approval permits one matching call.",
                action["decision"], action["approval_key"]
            ),
            _ => "Review this operation.".into(),
        }
    }
    fn button(
        &self,
        id: String,
        label: String,
        action: Value,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let disabled = self.busy;
        div()
            .id(SharedString::from(id))
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(label.clone()))
            .tab_index(if disabled { -1 } else { 0 })
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(6.0))
            .bg(Theme::of(cx).surface_card)
            .cursor_pointer()
            .when(disabled, |d| d.opacity(0.4))
            .on_click(cx.listener(move |page, _, _, cx| page.arm(action.clone(), cx)))
            .child(SharedString::from(label))
            .into_any_element()
    }
}
impl Render for WorldControls {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).clone();
        let mut root=div().id("world-controls-scroll").overflow_y_scroll().size_full().p(px(18.0)).flex().flex_col().gap(px(12.0)).child(div().text_size(px(20.0)).child("World permissions"))
            .child(div().text_color(theme.text_muted).child("Review definitions, bound each bot's routine writes, and inspect recorded calls. Company OS checks your authority and undo eligibility."))
            .child(div().id("world-refresh").role(gpui::Role::Button).aria_label("Refresh world permissions").tab_index(0).cursor_pointer().on_click(cx.listener(|page,_,_,cx|page.refresh(cx))).child(if self.busy {"Loading…"}else{"Refresh"}));
        if let Some(message) = &self.message {
            root = root.child(div().child(SharedString::from(message.clone())));
        }
        if let Some(action) = self.armed.clone() {
            root = root
                .child(
                    div()
                        .p(px(12.0))
                        .border_1()
                        .border_color(theme.border)
                        .child("Review this exact operation before confirming:")
                        .child(div().child(SharedString::from(self.review_description(&action))))
                        .child(
                            div()
                                .id("world-confirm")
                                .role(gpui::Role::Button)
                                .aria_label("Confirm world operation")
                                .tab_index(0)
                                .cursor_pointer()
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    page.perform(Some(action.clone()), cx)
                                }))
                                .child("Confirm"),
                        ),
                )
                .child(
                    div()
                        .id("world-cancel")
                        .role(gpui::Role::Button)
                        .aria_label("Cancel world operation")
                        .tab_index(0)
                        .cursor_pointer()
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.armed = None;
                            cx.notify();
                        }))
                        .child("Cancel"),
                );
        }
        let snapshot = self.snapshot.clone().unwrap_or_default();
        root = root.child(div().child("Definitions · first 100 versions"));
        for version in snapshot["versions"].as_array().into_iter().flatten() {
            let id = version["id"].as_str().unwrap_or("").to_owned();
            let name = version["name"].as_str().unwrap_or("").to_owned();
            let mut row = div()
                .p(px(12.0))
                .border_1()
                .border_color(theme.border)
                .child(SharedString::from(format!(
                    "{} · {} · {}",
                    name,
                    version["status"].as_str().unwrap_or(""),
                    version["effect"].as_str().unwrap_or("")
                )))
                .child(div().text_size(px(12.0)).child(SharedString::from(
                    version["source"].as_str().unwrap_or("").to_owned(),
                )));
            row = row.child(div().text_size(px(12.0)).child(SharedString::from(format!(
                "Checks: {} · Examples: {}",
                version["check_report"], version["examples"]
            ))));
            if version["status"] == "pending_review" {
                for decision in ["accept", "reject"] {
                    row = row.child(self.button(
                        format!("world-{decision}-{id}"),
                        decision.into(),
                        json!({"action":"definition","version_id":id,"decision":decision}),
                        cx,
                    ));
                }
            }
            if version["status"] == "accepted"
                && version["effect"] == "writes_state"
                && snapshot["active_definitions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|head| head["version_id"] == version["id"])
            {
                let selected = self
                    .selected_definition
                    .as_ref()
                    .is_some_and(|(_, v)| v == &id);
                row = row.child(
                    div()
                        .id(SharedString::from(format!("world-select-{id}")))
                        .role(gpui::Role::Button)
                        .aria_label("Choose write definition")
                        .tab_index(0)
                        .cursor_pointer()
                        .on_click(cx.listener(move |page, _, _, cx| {
                            page.selected_definition = Some((name.clone(), id.clone()));
                            cx.notify();
                        }))
                        .child(if selected {
                            "Selected for grant"
                        } else {
                            "Use for grant"
                        }),
                );
            }
            root = root.child(row);
        }
        root = root.child(div().child("Issue a bounded grant"));
        // Roster selection comes from the same company projection used by Bots.
        for agent in &self.agents {
            let id = agent.agent_id.clone();
            let name = agent.name.clone();
            let label = format!(
                "{}{}",
                name,
                if self.selected_agent.as_ref().is_some_and(|(a, _)| a == &id) {
                    " · selected"
                } else {
                    ""
                }
            );
            root = root.child(
                div()
                    .id(SharedString::from(format!("world-agent-{id}")))
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(label.clone()))
                    .tab_index(0)
                    .cursor_pointer()
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.selected_agent = Some((id.clone(), name.clone()));
                        cx.notify();
                    }))
                    .child(SharedString::from(label)),
            );
        }
        for input in &self.inputs {
            root = root.child(input.clone());
        }
        root = root.child(
            div()
                .id("world-issue")
                .role(gpui::Role::Button)
                .aria_label("Review new standing grant")
                .tab_index(0)
                .cursor_pointer()
                .on_click(cx.listener(|page, _, _, cx| page.issue(cx)))
                .child("Review grant"),
        );
        for grant in snapshot["grants"].as_array().into_iter().flatten() {
            let id = grant["id"].as_str().unwrap_or("");
            let mut row = div()
                .p(px(12.0))
                .border_1()
                .border_color(theme.border)
                .child(SharedString::from(format!(
                    "{} · bot {} · prefix {} · {} calls / {} writes left · expires {}",
                    grant["name"],
                    grant["agent_id"],
                    grant["key_prefix"],
                    grant["remaining_calls"],
                    grant["remaining_writes"],
                    grant["expires_at"]
                )));
            if grant["revoked_at"].is_null() {
                row = row.child(self.button(
                    format!("world-revoke-{id}"),
                    "Review revoke".into(),
                    json!({"action":"revoke_grant","grant_id":id}),
                    cx,
                ));
            } else {
                row = row.child("Revoked");
            }
            root = root.child(row);
        }
        root = root.child(div().child("Exact approvals"));
        root = root.child(div().text_color(theme.text_muted).child("Requests and arguments come from bots. Verify the intended effect before approving one matching call."));
        for approval in snapshot["approvals"].as_array().into_iter().flatten() {
            let id = approval["id"].as_str().unwrap_or("");
            let mut row = div().child(SharedString::from(format!(
                "{} · requester {} · expires {} · call {} · write keys {} · arguments {} · expression {}",
                approval["summary"],
                approval["requested_by"],
                approval["expires_at"],
                approval["world_call"]["name"],
                approval["world_call"]["write_keys"],
                approval["world_call"]["args"],
                approval["world_call"]["expression"].as_str().unwrap_or("Named definition")
            )));
            let native = approval["action_type"].as_str() == Some("native_action");
            if native {
                let action = &approval["native_action"];
                row = row.child(div().child(SharedString::from(format!(
                    "Kind {} · targets {} · command {} · egress {} · risk {} · effect {} · required authority {} · run {} · task {}",
                    action["kind"], action["targets"], action["command"], action["egress_domain"], action["risk_score"], action["effect_class"], action["required_authority"], approval["run_id"], approval["task_id"]
                ))));
            }
            for decision in ["approve", "reject"] {
                let action = if native {
                    json!({"action":"native_approval","approval_request_id":id,"decision":decision})
                } else {
                    json!({"action":"approval","approval_key":approval["approval_key"],"decision":decision,"reason":null})
                };
                row = row.child(self.button(
                    format!("world-approval-{decision}-{id}"),
                    decision.into(),
                    action,
                    cx,
                ));
            }
            root = root.child(row);
        }
        root = root.child(div().child("Call history · latest 50 events"));
        for event in snapshot["events"].as_array().into_iter().flatten() {
            let id = event["id"].as_str().unwrap_or("");
            let mut row = div().child(SharedString::from(format!(
                "{} · {} · {}",
                event["kind"], event["name"], event["created_at"]
            )));
            row = row.child(div().text_size(px(12.0)).child(SharedString::from(format!(
                "Actor: {} · Written keys: {}",
                event["actor"], event["payload"]["writes"]
            ))));
            if event["kind"] == "called"
                && event["payload"]["ok"] == true
                && !snapshot["events"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|other| {
                        other["kind"] == "undone" && other["payload"]["undo_of"] == event["id"]
                    })
                && event["payload"]["writes"]
                    .as_array()
                    .is_some_and(|w| !w.is_empty())
            {
                row = row.child(self.button(
                    format!("world-undo-{id}"),
                    "Review undo (server checks eligibility)".into(),
                    json!({"action":"undo","event_id":id}),
                    cx,
                ));
            }
            root = root.child(row);
        }
        root.into_any_element()
    }
}
