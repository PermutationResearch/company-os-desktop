//! Local desktop adapter for the shared semantic Company OS actions.
//!
//! The host owns the checkout and command. The renderer supplies only an action
//! identifier; completion is the CLI's semantic receipt, never a shell exit.

use std::{path::PathBuf, process::Stdio, time::Duration};

use company_os_viewport::sanitize_public_text;
use serde::Deserialize;
use serde_json::Value;
use tokio::{io::AsyncReadExt, process::Command};
use zeron_proto::WorkspaceScope;
use zeron_rpc::{RpcError, RpcReply, methods};

const MAX_OUTPUT: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct CompanyControlRpc {
    repository: Option<PathBuf>,
    allow_local_control: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvokeParams {
    action: String,
}

impl CompanyControlRpc {
    pub fn from_env(scope: WorkspaceScope) -> Self {
        // Reuse the bundle's host-owned checkout pointer used by Beads and the
        // launcher. A renderer or model may never override this path.
        let repository = std::env::var_os("HSMII_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                let executable = std::env::current_exe().ok()?;
                let pointer = executable.parent()?.parent()?.join("Resources/hsmii-home");
                let value = std::fs::read_to_string(pointer).ok()?;
                let value = value.trim();
                (!value.is_empty()).then(|| PathBuf::from(value))
            });
        Self {
            repository,
            // A synced runtime is remotely addressable. Local lifecycle is an
            // operator capability and must never become a relay command.
            allow_local_control: scope != WorkspaceScope::Synced,
        }
    }

    pub fn handles(method: &str) -> bool {
        matches!(
            method,
            methods::READ_COMPANY_CONTROL | methods::INVOKE_COMPANY_CONTROL_ACTION
        )
    }

    pub async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
        let action = if method == methods::READ_COMPANY_CONTROL {
            if !params.as_object().is_some_and(|object| object.is_empty()) {
                return Err(RpcError::BadParams(
                    "Company control accepts no host overrides".into(),
                ));
            }
            "cockpit.refresh".to_owned()
        } else {
            serde_json::from_value::<InvokeParams>(params)
                .map_err(|_| {
                    RpcError::BadParams("Expected only a Company OS action identifier".into())
                })?
                .action
        };
        if !self.allow_local_control {
            return Err(RpcError::BadParams(
                "Company control actions require a device-local workspace".into(),
            ));
        }
        admit_action(&action)?;
        let repository = self
            .repository
            .as_ref()
            .filter(|root| root.is_absolute() && root.join("scripts/company-os").is_file())
            .ok_or_else(|| {
                RpcError::Failed("Company OS checkout is not configured on this device".into())
            })?;
        let completion = run_action(repository, &action).await?;
        RpcReply::value(&completion)
    }
}

fn admit_action(action: &str) -> Result<(), RpcError> {
    match action {
        "cockpit.refresh" => Ok(()),
        "workspace.start" => Ok(()),
        _ => Err(RpcError::BadParams(
            "Unsupported Company OS desktop action".into(),
        )),
    }
}

async fn run_action(repository: &std::path::Path, action: &str) -> Result<Value, RpcError> {
    let mut command = Command::new("/bin/bash");
    // Finder starts with a minimal PATH. Resolve Node/npm from established host
    // install locations while preserving the host's own custom tool paths.
    let mut paths = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if let Some(inherited) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&inherited));
    }
    let path = std::env::join_paths(paths)
        .map_err(|_| RpcError::Failed("Host executable search path is invalid".into()))?;
    command
        .env("PATH", path)
        .current_dir(repository)
        .arg(repository.join("scripts/company-os"))
        .args(["action", "invoke", action, "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| RpcError::Failed("Company OS action could not start".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RpcError::Failed("Company OS action output is unavailable".into()))?;
    let completed = async {
        let mut bytes = Vec::new();
        stdout
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| RpcError::Failed("Company OS action output could not be read".into()))?;
        if bytes.len() as u64 > MAX_OUTPUT {
            return Err(RpcError::Failed(
                "Company OS action exceeds the desktop output limit".into(),
            ));
        }
        let status = child
            .wait()
            .await
            .map_err(|_| RpcError::Failed("Company OS action did not complete".into()))?;
        let completion = validate_completion(action, &bytes)?;
        // The shared CLI exits 1 for a failed semantic action. Preserve that
        // original failure receipt; an exit 1 can never carry successful proof.
        if !status.success() && completion["status"] != "failed" {
            return Err(RpcError::Failed(
                "Company OS action process failed; completion remains unverified".into(),
            ));
        }
        Ok(completion)
    };
    let deadline = if action == "workspace.start" {
        360
    } else {
        130
    };
    tokio::time::timeout(Duration::from_secs(deadline), completed)
        .await
        .map_err(|_| {
            RpcError::Failed("Company OS action timed out; completion remains unverified".into())
        })?
}

fn validate_completion(action: &str, bytes: &[u8]) -> Result<Value, RpcError> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|_| {
        RpcError::Failed("Company OS action returned invalid completion JSON".into())
    })?;
    let valid = value["schema"] == "hsm.company_os.action_completion.v1"
        && value["action"] == action
        && value["operationId"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 128)
        && value["chatReplyVerified"] == false
        && match value["status"].as_str() {
            Some("failed") => value["evidence"] == "failure" && value["error"].is_string(),
            Some("succeeded") if action == "cockpit.refresh" => {
                value["evidence"] == "snapshot_observed"
                    && value["data"]["schema"] == "hsm.company_os.workspace_readiness.v1"
                    && value["data"]["checks"].is_array()
            }
            Some("succeeded") if action == "workspace.start" => {
                value["evidence"] == "runtime_ready"
                    && value["data"]["runtime_ready"] == true
                    && value["data"]["workspace_url"]
                        .as_str()
                        .is_some_and(local_workspace_url)
            }
            _ => false,
        };
    if !valid {
        return Err(RpcError::Failed(
            "Company OS action did not return verified semantic completion".into(),
        ));
    }
    sanitize_strings(&mut value);
    Ok(value)
}

fn local_workspace_url(text: &str) -> bool {
    reqwest::Url::parse(text).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    })
}

fn sanitize_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = sanitize_public_text(text).chars().take(4000).collect(),
        Value::Array(items) => items.iter_mut().for_each(sanitize_strings),
        Value::Object(fields) => fields.values_mut().for_each(sanitize_strings),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    fn fixture_script(root: &std::path::Path, source: &str) {
        std::fs::create_dir(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/company-os"), source).unwrap();
    }

    // run_action starts the bash launcher at /bin/bash, which Windows does not
    // have, so the process-lifecycle fixtures below only exist on Unix.
    #[cfg(unix)]
    #[tokio::test]
    async fn awaits_process_completion_even_after_a_success_receipt_is_printed() {
        let root = tempfile::tempdir().unwrap();
        fixture_script(
            root.path(),
            r#"printf '%s\n' '{"schema":"hsm.company_os.action_completion.v1","operationId":"one","action":"workspace.start","status":"succeeded","evidence":"runtime_ready","chatReplyVerified":false,"data":{"runtime_ready":true,"workspace_url":"http://localhost:3050"}}'
touch started
while [ ! -f released ]; do sleep 0.01; done
"#,
        );
        let repository = root.path().to_path_buf();
        let operation =
            tokio::spawn(async move { run_action(&repository, "workspace.start").await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !root.path().join("started").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let prematurely_finished = operation.is_finished();
        std::fs::write(root.path().join("released"), "release").unwrap();
        let completion = operation.await.unwrap().unwrap();
        assert!(
            !prematurely_finished,
            "a printed receipt alone cannot finish an owned process"
        );
        assert_eq!(completion["evidence"], "runtime_ready");
    }

    // run_action starts the bash launcher at /bin/bash, which Windows does not
    // have, so the process-lifecycle fixtures below only exist on Unix.
    #[cfg(unix)]
    #[tokio::test]
    async fn preserves_shared_failure_receipt_from_nonzero_cli_exit() {
        let root = tempfile::tempdir().unwrap();
        fixture_script(
            root.path(),
            r#"printf '%s\n' '{"schema":"hsm.company_os.action_completion.v1","operationId":"failed-one","action":"workspace.start","status":"failed","evidence":"failure","chatReplyVerified":false,"error":"Stale launcher lock; inspect ownership"}'
exit 1
"#,
        );
        let completion = run_action(root.path(), "workspace.start").await.unwrap();
        assert_eq!(completion["operationId"], "failed-one");
        assert_eq!(
            completion["error"],
            "Stale launcher lock; inspect ownership"
        );
    }

    #[tokio::test]
    async fn refuses_paths_and_arbitrary_commands_before_execution() {
        let rpc = CompanyControlRpc {
            repository: None,
            allow_local_control: true,
        };
        for params in [
            json!({"action":"workspace.start","path":"/tmp"}),
            json!({"action":"shell.exec"}),
            json!({"action":"workspace.start","targetDeviceId":"remote"}),
        ] {
            assert!(matches!(
                rpc.handle(methods::INVOKE_COMPANY_CONTROL_ACTION, params)
                    .await,
                Err(RpcError::BadParams(_))
            ));
        }
    }

    #[tokio::test]
    async fn remotely_addressable_runtime_refuses_local_control_before_checkout_lookup() {
        let rpc = CompanyControlRpc {
            repository: None,
            allow_local_control: false,
        };
        for (method, params) in [
            (
                methods::INVOKE_COMPANY_CONTROL_ACTION,
                json!({"action":"workspace.start"}),
            ),
            (methods::READ_COMPANY_CONTROL, json!({})),
        ] {
            assert!(matches!(
                rpc.handle(method, params).await,
                Err(RpcError::BadParams(_))
            ));
        }
    }

    #[test]
    fn successful_exit_is_not_runtime_completion() {
        let response = json!({"schema":"hsm.company_os.action_completion.v1","operationId":"one","action":"workspace.start","status":"succeeded","evidence":"runtime_ready","chatReplyVerified":false,"data":{"runtime_ready":false,"workspace_url":"http://localhost:3050"}});
        assert!(
            validate_completion("workspace.start", &serde_json::to_vec(&response).unwrap())
                .is_err()
        );
    }

    #[test]
    fn readiness_observation_preserves_unknown_checks_without_chat_claim() {
        let response = json!({"schema":"hsm.company_os.action_completion.v1","operationId":"one","action":"cockpit.refresh","status":"succeeded","evidence":"snapshot_observed","chatReplyVerified":false,"data":{"schema":"hsm.company_os.workspace_readiness.v1","runtimeReady":false,"ready":false,"checks":[{"id":"model_access","status":"unknown"}]}});
        assert_eq!(
            validate_completion("cockpit.refresh", &serde_json::to_vec(&response).unwrap())
                .unwrap(),
            response
        );
    }

    #[test]
    fn completion_keeps_failure_and_redacts_secrets() {
        let response = json!({"schema":"hsm.company_os.action_completion.v1","operationId":"one","action":"workspace.start","status":"failed","evidence":"failure","chatReplyVerified":false,"error":"Authorization: Bearer secret"});
        let projected =
            validate_completion("workspace.start", &serde_json::to_vec(&response).unwrap())
                .unwrap();
        assert_eq!(projected["status"], "failed");
        assert!(!projected["error"].as_str().unwrap().contains("secret"));
    }
}
