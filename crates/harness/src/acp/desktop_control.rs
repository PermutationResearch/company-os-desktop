//! Desktop tools use a separate broker surface and require explicit signed
//! admission. Provider adapters cannot turn an arbitrary MCP name into authority.
use super::*;

const TOOLS: [&str; 2] = ["company_os_desktop_observe", "company_os_desktop_computer"];

pub(super) fn is_desktop_tool(tool: &str) -> bool {
    TOOLS.contains(&tool)
}

pub(super) fn is_company_tool(server: &str, tool: &str) -> bool {
    if is_desktop_tool(tool) {
        server == "company-os-desktop"
    } else {
        server == "company-os"
    }
}

pub(super) fn descriptor(runtime: &GovernedRuntime, command: &str, env: &[Value]) -> Option<Value> {
    if !TOOLS.iter().all(|tool| {
        runtime
            .grant
            .mcp_tools
            .iter()
            .any(|allowed| allowed == tool)
    }) {
        return None;
    }
    let mut env = env.to_vec();
    env.push(json!({"name":"COMPANY_OS_BROKER_MCP_SURFACE","value":"desktop"}));
    env.push(json!({"name":"HSM_COMPANY_DESKTOP_API_BASE","value":runtime.binding.api_base}));
    Some(json!({"name":"company-os-desktop","command":command,"args":["--mcp"],"env":env}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_tools_require_the_desktop_server_and_signed_grant() {
        let mut runtime = fixture();
        let call = ToolCall::Mcp {
            server: "company-os-desktop".into(),
            tool: TOOLS[0].into(),
            input: None,
        };
        assert_eq!(
            native_action_disposition(&runtime.grant, &call),
            NativeActionDisposition::Consequential
        );
        runtime.grant.mcp_tools = TOOLS.iter().map(|name| (*name).into()).collect();
        assert_eq!(
            native_action_disposition(&runtime.grant, &call),
            NativeActionDisposition::BrokeredMcp
        );
        for (server, tool) in [
            ("company-os", TOOLS[0]),
            ("untrusted", TOOLS[1]),
            ("company-os-desktop", "company_os_health"),
        ] {
            let call = ToolCall::Mcp {
                server: server.into(),
                tool: tool.into(),
                input: None,
            };
            assert_eq!(
                native_action_disposition(&runtime.grant, &call),
                NativeActionDisposition::Consequential
            );
        }
    }

    #[test]
    fn desktop_descriptor_requires_both_tools_and_uses_authenticated_api_binding() {
        let mut runtime = fixture();
        assert_eq!(governed_mcp_servers(Some(&runtime)).unwrap().len(), 1);
        runtime.grant.mcp_tools.push(TOOLS[0].into());
        assert_eq!(governed_mcp_servers(Some(&runtime)).unwrap().len(), 1);
        runtime.grant.mcp_tools.push(TOOLS[1].into());
        let descriptors = governed_mcp_servers(Some(&runtime)).unwrap();
        assert_eq!(descriptors.len(), 2);
        assert_eq!(descriptors[1]["name"], "company-os-desktop");
        let env = descriptors[1]["env"].as_array().unwrap();
        assert!(env.contains(&json!({"name":"COMPANY_OS_BROKER_MCP_SURFACE","value":"desktop"})));
        assert!(env.contains(
            &json!({"name":"HSM_COMPANY_DESKTOP_API_BASE","value":"http://127.0.0.1:4567"})
        ));
        assert!(!descriptors[1].to_string().contains("fixture-secret"));
    }

    fn fixture() -> GovernedRuntime {
        GovernedRuntime {
            device_issued_task_binding: false,
            grant_file: None,
            renewal: None,
            renewal_retry_at: None,
            binding: CompanyOsBinding {
                api_base: "http://127.0.0.1:4567".into(),
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal_token: "fixture-secret".into(),
                api_bearer_token: "fixture-secret".into(),
                run_capability_verifying_key: vec![0; 32],
            },
            grant: CompanyOsRuntimeGrant {
                company_id: "00000000-0000-4000-8000-000000000001".into(),
                principal: "owner".into(),
                scopes: "company_os:tasks".into(),
                provider: "codex".into(),
                host_model_binding: HostModelBinding::zeron_selected(
                    "codex",
                    "openai-codex/gpt-5.5",
                    "zeron-desktop:fixture",
                )
                .unwrap(),
                run_id: "00000000-0000-4000-8000-000000000002".into(),
                policy_version: Some("v1".into()),
                signed_payload: "payload".into(),
                signature: "signature".into(),
                mcp_tools: vec!["company_os_health".into()],
                workspace_roots: vec!["/workspace".into()],
                command_prefixes: vec![],
                egress_domains: vec![],
                allow_subagents: false,
                risk_ceiling: 0.65,
                expires_at_unix: i64::MAX,
            },
            broker_executable: PathBuf::from("/opt/company-os-provider-broker"),
        }
    }
}
