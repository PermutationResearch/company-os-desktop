//! Restrictions from the authenticated bridge's private child environment.
//! The bridge checks live authorization before each request; this is the
//! independent local execution ceiling, never a replacement for revocation.

use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::Value;
use zeron_doc::OutsideAgentCommand;
use zeron_proto::{Chat, SandboxLevel, Space};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OutsideAgentMode {
    ReadOnly,
    ManageChats,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutsideAgentGrant {
    pub id: String,
    pub company_id: String,
    pub client_id: String,
    pub mode: OutsideAgentMode,
    pub project_ids: Option<Vec<String>>,
    pub device_id: String,
    pub sandbox: SandboxLevel,
}

impl OutsideAgentGrant {
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let shape: Value = serde_json::from_str(raw).context("invalid outside agent grant")?;
        ensure!(
            shape.get("project_ids").is_some(),
            "outside agent project scope is required"
        );
        let grant: Self = serde_json::from_str(raw).context("invalid outside agent grant")?;
        ensure!(
            [
                &grant.id,
                &grant.company_id,
                &grant.client_id,
                &grant.device_id
            ]
            .iter()
            .all(|value| !value.trim().is_empty() && value.len() <= 256),
            "outside agent grant identities must be nonempty"
        );
        ensure!(
            grant.sandbox == SandboxLevel::WorkspaceWrite,
            "unsupported outside agent ceiling"
        );
        ensure!(
            grant.project_ids.as_ref().is_none_or(|ids| ids.len() <= 500
                && ids
                    .iter()
                    .all(|id| !id.trim().is_empty() && id.len() <= 256)),
            "invalid outside agent project scope"
        );
        Ok(grant)
    }

    pub fn from_env() -> anyhow::Result<Option<Self>> {
        match std::env::var("ZERON_OUTSIDE_AGENT_GRANT") {
            Ok(raw) => Self::parse(&raw).map(Some),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(error).context("invalid outside agent environment"),
        }
    }

    pub fn allows_tool(&self, name: &str) -> bool {
        matches!(
            name,
            "list_devices"
                | "list_projects"
                | "list_harnesses"
                | "list_models"
                | "list_chats"
                | "get_chat"
                | "read_chat"
                | "wait_for_turn"
        ) || self.mode == OutsideAgentMode::ManageChats
            && matches!(
                name,
                "create_chat" | "send_message" | "interrupt_chat" | "archive_chat"
            )
    }

    pub fn allows_project(&self, id: &str) -> bool {
        self.project_ids
            .as_ref()
            .is_none_or(|ids| ids.iter().any(|allowed| allowed == id))
    }

    pub fn allows_space(&self, space: &Space) -> bool {
        space.device_id == self.device_id && self.allows_project(&space.id)
    }

    pub fn allows_chat(&self, chat: &Chat) -> bool {
        chat.device_id == self.device_id
            && chat
                .space_id
                .as_deref()
                .is_some_and(|id| self.allows_project(id))
    }

    pub fn check_write(&self, chat: &Chat) -> anyhow::Result<()> {
        ensure!(
            self.mode == OutsideAgentMode::ManageChats && self.allows_chat(chat),
            "chat is outside the approved scope"
        );
        ensure!(
            chat.config
                .as_ref()
                .is_some_and(|config| config.sandbox != SandboxLevel::DangerFullAccess),
            "outside agents cannot manage chats with missing or stronger sandbox permissions"
        );
        Ok(())
    }

    pub fn command(&self, chat: &Chat) -> anyhow::Result<OutsideAgentCommand> {
        self.check_write(chat)?;
        Ok(OutsideAgentCommand {
            grant_id: self.id.clone(),
            company_id: self.company_id.clone(),
            client_id: self.client_id.clone(),
            device_id: self.device_id.clone(),
            project_id: chat.space_id.clone().unwrap(),
            sandbox: self.sandbox,
        })
    }

    pub fn constrain_args(&self, name: &str, args: &mut Value) -> anyhow::Result<()> {
        ensure!(
            self.allows_tool(name),
            "tool is not permitted by the outside agent grant"
        );
        let object = args
            .as_object_mut()
            .context("arguments must be an object")?;
        if let Some(device) = object.get("device") {
            ensure!(
                device.as_str() == Some(self.device_id.as_str()),
                "device is outside the approved scope"
            );
        }
        if matches!(
            name,
            "list_projects" | "list_harnesses" | "list_models" | "list_chats" | "create_chat"
        ) {
            object.insert("device".into(), Value::String(self.device_id.clone()));
        }
        if name == "create_chat" {
            ensure!(
                object
                    .get("project")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty()),
                "outside agents must select an approved project"
            );
            ensure!(
                !["cwd", "branch", "parent"]
                    .iter()
                    .any(|key| object.contains_key(*key)),
                "outside agents cannot override cwd, branch, or parent"
            );
            ensure!(
                object.get("kind").is_none_or(|kind| kind == "chat"),
                "outside agents can create only standalone chats"
            );
            ensure!(
                object
                    .get("sandbox")
                    .is_none_or(|value| value == "read-only" || value == "workspace-write"),
                "sandbox exceeds the outside agent ceiling"
            );
            object.insert("kind".into(), Value::String("chat".into()));
        }
        if name == "send_message" {
            ensure!(
                object
                    .get("mode")
                    .is_none_or(|mode| mode == "auto" || mode == "run"),
                "outside agents support bounded run delivery; queue and steer require human control"
            );
            object.insert("mode".into(), Value::String("run".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_or_incomplete_grants_fail_closed() {
        for raw in [
            "",
            "{}",
            "null",
            "{not-json}",
            r#"{"id":"g","company_id":"c","client_id":"a","device_id":"d","mode":"read_only","sandbox":"workspace-write"}"#,
            r#"{"id":"g","company_id":"c","client_id":"a","device_id":"d","mode":"manage_chats","sandbox":"danger-full-access","project_ids":null}"#,
        ] {
            assert!(
                OutsideAgentGrant::parse(raw).is_err(),
                "invalid grant was accepted: {raw}"
            );
        }
    }
}
