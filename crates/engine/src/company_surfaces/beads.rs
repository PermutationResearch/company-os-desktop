//! Read the host-bound engineering ledger without syncing or importing tasks.

use std::{path::PathBuf, process::Stdio, time::Duration};

use company_os_viewport::sanitize_public_text;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command};
use zeron_rpc::{RepositoryBead, RepositoryBeadsSnapshot};

const MAX_ISSUES: usize = 500;
const MAX_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

pub(super) async fn read_repository_beads() -> Result<RepositoryBeadsSnapshot, String> {
    let root = repository_root().ok_or("Connect a repository before reading Beads")?;
    let root = root.as_path();
    if !root.is_absolute() || !root.join(".beads").is_dir() {
        return Err("The configured repository has no Beads ledger".into());
    }
    let repository_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Repository");
    // Finder-launched desktop apps may not inherit the login shell's PATH.
    let installed_br = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|home| {
            [home.join(".local/bin/br"), home.join(".cargo/bin/br")]
                .into_iter()
                .find(|path| path.is_file())
        })
        .unwrap_or_else(|| "br".into());
    let mut command = Command::new(installed_br);
    command
        .current_dir(root)
        .args([
            "--no-auto-flush",
            "--no-auto-import",
            "list",
            "--json",
            "--sort",
            "priority",
            "--limit",
            "501",
            "--deferred",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| "Beads could not start; check that br is installed")?;
    let stdout = child.stdout.take().ok_or("Beads output is unavailable")?;
    let read = async {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_OUTPUT_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "Beads output could not be read")?;
        if bytes.len() as u64 > MAX_OUTPUT_BYTES {
            return Err("Beads output exceeds the desktop limit".into());
        }
        let status = child.wait().await.map_err(|_| "Beads did not complete")?;
        if !status.success() {
            return Err("Beads could not read the configured repository".into());
        }
        project_snapshot(repository_name, &bytes)
    };
    tokio::time::timeout(Duration::from_secs(8), read)
        .await
        .map_err(|_| "Beads took too long to respond".to_owned())?
}

fn repository_root() -> Option<PathBuf> {
    if let Some(root) = super::env_value("HSMII_HOME") {
        return Some(PathBuf::from(root));
    }
    // Finder does not inherit the login shell's environment. The installed
    // bundle already records the verified source checkout for its launcher;
    // use that same pointer for this read-only repository view.
    let executable = std::env::current_exe().ok()?;
    let pointer = executable.parent()?.parent()?.join("Resources/hsmii-home");
    let root = std::fs::read_to_string(pointer).ok()?;
    let root = root.trim();
    (!root.is_empty()).then(|| PathBuf::from(root))
}

fn public_text(value: &str, limit: usize) -> String {
    sanitize_public_text(value)
        .chars()
        .filter(|character| !character.is_control() || *character == '\n' || *character == '\t')
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn optional_text(value: &Value, field: &str, limit: usize) -> Option<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(|text| public_text(text, limit))
        .filter(|text| !text.is_empty())
}

/// Projects the CLI's current envelope (and older bare-array responses) into
/// public fields. Unknown priorities stay unknown rather than becoming P0.
fn project_snapshot(
    repository_name: &str,
    bytes: &[u8],
) -> Result<RepositoryBeadsSnapshot, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| "Beads returned invalid JSON")?;
    let rows = value
        .as_array()
        .or_else(|| value.get("issues").and_then(Value::as_array))
        .ok_or("Beads returned an unsupported response")?;
    let truncated = rows.len() > MAX_ISSUES
        || value
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let mut issues = Vec::new();
    for row in rows.iter().take(MAX_ISSUES) {
        let id = optional_text(row, "id", 128).ok_or("A Bead is missing its identity")?;
        let title = optional_text(row, "title", 300).ok_or("A Bead is missing its title")?;
        issues.push(RepositoryBead {
            id,
            title,
            status: optional_text(row, "status", 40).unwrap_or_else(|| "unknown".into()),
            priority: row
                .get("priority")
                .and_then(Value::as_u64)
                .filter(|priority| *priority <= 4)
                .map(|priority| priority as u8),
            issue_type: optional_text(row, "issue_type", 40).unwrap_or_else(|| "task".into()),
            assignee: optional_text(row, "assignee", 120),
            description: optional_text(row, "description", 2000),
        });
    }
    Ok(RepositoryBeadsSnapshot {
        repository_name: public_text(repository_name, 120),
        issues,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn current_ledger_preserves_priority_and_work_status() {
        let priorities = [
            json!(0),
            json!(1),
            json!(2),
            json!(3),
            json!(4),
            Value::Null,
            json!(-1),
            json!(5),
            json!("0"),
        ];
        let rows = priorities.iter().enumerate().map(|(index, priority)| json!({
            "id": format!("hsm-{index}"), "title": "Work", "priority": priority,
            "status": if index % 2 == 0 { "blocked" } else { "in_progress" }, "issue_type": "bug"
        })).collect::<Vec<_>>();
        let snapshot = project_snapshot(
            "example",
            &serde_json::to_vec(&json!({"issues":rows,"has_more":false})).unwrap(),
        )
        .unwrap();
        assert_eq!(
            snapshot
                .issues
                .iter()
                .map(|issue| issue.priority)
                .collect::<Vec<_>>(),
            vec![
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                None,
                None,
                None,
                None
            ]
        );
        assert_eq!(snapshot.issues[0].status, "blocked");
        assert_eq!(snapshot.issues[1].status, "in_progress");
        assert!(!snapshot.truncated);
    }

    #[test]
    fn snapshot_bounds_public_data_and_reports_remaining_work() {
        let row = json!({"id":"hsm-one", "title":"x".repeat(400), "description":"Authorization: Bearer secret", "assignee":"Sam\u{0000}", "status":"deferred"});
        let snapshot = project_snapshot(
            "repo",
            &serde_json::to_vec(&vec![row.clone(); 501]).unwrap(),
        )
        .unwrap();
        assert_eq!(snapshot.issues.len(), 500);
        assert!(snapshot.truncated);
        assert_eq!(snapshot.issues[0].title.len(), 300);
        assert!(
            !snapshot.issues[0]
                .description
                .as_ref()
                .unwrap()
                .contains("secret")
        );
        assert_eq!(snapshot.issues[0].assignee.as_deref(), Some("Sam"));
        let page = project_snapshot(
            "repo",
            &serde_json::to_vec(&json!({"issues":[row], "has_more":true})).unwrap(),
        )
        .unwrap();
        assert!(
            page.truncated,
            "the CLI can truncate before the desktop row limit"
        );
    }

    #[tokio::test]
    async fn rpc_rejects_repository_override_before_requiring_company_connection() {
        use zeron_rpc::{RpcError, RpcService, methods};
        let rpc = super::super::CompanySurfacesRpc {
            client: Err("No company connected".into()),
            reload_binding: false,
            live_models: Default::default(),
            connector_sign_in: Default::default(),
            agent_builder: Default::default(),
        };
        let result = rpc
            .handle(methods::READ_REPOSITORY_BEADS, json!({"path":"/tmp"}))
            .await;
        assert!(
            matches!(result, Err(RpcError::BadParams(_))),
            "repository selection must stay host-owned"
        );
    }
}
