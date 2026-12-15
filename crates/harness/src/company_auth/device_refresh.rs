//! Renew the selected company's short-lived principal from this Mac's
//! authorized device key. The key and principal stay in the host process.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{CompanyOsBinding, active_company_binding_file, read_protected_binding};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceIdentity {
    schema: String,
    device_id: String,
    private_key_pkcs8_base64: String,
}

#[derive(Deserialize)]
struct Exchange {
    company_id: String,
    credential: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
}

/// The desktop worker carries exactly these scopes; anything wider is refused.
const DESKTOP_WORKER_SCOPES: [&str; 2] = [super::TASK_SCOPE, "company_os:assignments"];

fn is_desktop_worker_scope_list(scopes: Option<&[String]>) -> bool {
    scopes.is_some_and(|scopes| {
        scopes.len() == DESKTOP_WORKER_SCOPES.len()
            && DESKTOP_WORKER_SCOPES
                .iter()
                .all(|scope| scopes.iter().any(|granted| granted == scope))
    })
}

async fn device_identity() -> Result<DeviceIdentity, String> {
    let mut command = Command::new("/usr/bin/security");
    command.args([
        "find-generic-password",
        "-s",
        "com.hsmii.company-os.device-identity",
        "-a",
        "primary",
        "-w",
    ]);
    let stdout = keychain_output(command, Duration::from_secs(3)).await?;
    let identity: DeviceIdentity = serde_json::from_slice(&stdout)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    if identity.schema != "hsm.company_os.device_identity.v1"
        || Uuid::parse_str(&identity.device_id).is_err()
    {
        return Err("Company OS device key has an invalid identity".into());
    }
    Ok(identity)
}

/// The child is guarded even when the caller cancels. Normal and timed-out
/// completion explicitly wait for it; key material never leaves stdout memory.
async fn keychain_output(mut command: Command, budget: Duration) -> Result<Vec<u8>, String> {
    const MAX_BYTES: usize = 128 * 1024;
    let mut child = command
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Company OS device key is unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Company OS device key is unavailable")?;
    let result = tokio::time::timeout(budget, async {
        tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|_| "Company OS device key is unavailable".to_owned())
            },
            async {
                let mut bytes = Vec::new();
                stdout
                    .take((MAX_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| "Company OS device key is unavailable".to_owned())?;
                if bytes.len() > MAX_BYTES {
                    return Err("Company OS device key has an invalid format".to_owned());
                }
                Ok(bytes)
            }
        )
    })
    .await;
    match result {
        Ok(Ok((status, bytes))) if status.success() => Ok(bytes),
        Ok(Ok(_)) => Err("Company OS device key is unavailable".into()),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(
                "Company OS device key is temporarily unavailable; unlock this Mac and retry"
                    .into(),
            )
        }
    }
}

fn binding_path(binding: &CompanyOsBinding) -> Result<std::path::PathBuf, String> {
    let path = active_company_binding_file()?
        .ok_or_else(|| "No selected Company OS device binding is available".to_owned())?;
    let values = read_protected_binding(&path)?;
    if values.get("HSM_COMPANY_ID") != Some(&binding.company_id)
        || values.get("HSM_PRINCIPAL_TOKEN") != Some(&binding.principal_token)
    {
        return Err("The selected Company OS binding changed during renewal".into());
    }
    Ok(path)
}

fn validate_principal_credential(credential: &str) -> Result<(), String> {
    if !credential.starts_with("hsmp_")
        || credential.len() > 512
        || credential
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Company OS returned an invalid principal credential".into());
    }
    Ok(())
}

fn replace_private_binding(path: &Path, company_id: &str, credential: &str) -> Result<(), String> {
    validate_principal_credential(credential)?;
    let parent = path.parent().ok_or("Company OS binding path is invalid")?;
    let temporary = parent.join(format!(".company-binding-{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| "Company OS could not save renewed access".to_owned())?;
        write!(
            file,
            "HSM_COMPANY_ID={company_id}\nHSM_PRINCIPAL_TOKEN={credential}\n"
        )
        .map_err(|_| "Company OS could not save renewed access".to_owned())?;
        file.sync_all()
            .map_err(|_| "Company OS could not save renewed access".to_owned())?;
        std::fs::rename(&temporary, path)
            .map_err(|_| "Company OS could not save renewed access".to_owned())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

async fn signed_exchange(
    binding: &CompanyOsBinding,
    identity: &DeviceIdentity,
    exchange_kind: &str,
) -> Result<Exchange, String> {
    let key_der = STANDARD
        .decode(identity.private_key_pkcs8_base64.as_bytes())
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    let key = SigningKey::from_pkcs8_der(&key_der)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    let endpoint = format!(
        "/api/company/companies/{}/human-access/{exchange_kind}",
        binding.company_id,
    );
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "Company OS device clock is unavailable".to_owned())?
        .as_secs();
    let nonce = Uuid::new_v4();
    let empty_digest = format!("{:x}", Sha256::digest(b""));
    let proof = format!(
        "hsm.company_os.device_request.v1\n{}\n{timestamp}\n{nonce}\nPOST\n{endpoint}\n{empty_digest}",
        identity.device_id
    );
    let signature = STANDARD.encode(key.sign(proof.as_bytes()).to_bytes());
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| "Company OS access renewal is unavailable".to_owned())?
        .post(format!("{}{}", binding.api_base, endpoint))
        .bearer_auth(&binding.api_bearer_token)
        .header("x-hsm-device-id", &identity.device_id)
        .header("x-hsm-device-timestamp", timestamp.to_string())
        .header("x-hsm-device-nonce", nonce.to_string())
        .header("x-hsm-device-signature", signature)
        .send()
        .await
        .map_err(|_| {
            "Company OS access renewal is temporarily unavailable; check the local runtime connection"
                .to_owned()
        })?;
    let status = response.status();
    if !status.is_success() {
        // An old or restarting runtime is not evidence that the device lost
        // its authorization. Keep real refusals final and never expose the
        // untrusted response body, which may contain credential material.
        return Err(match status.as_u16() {
            401 | 403 => "This device is no longer authorized for the selected company".into(),
            404 | 405 => format!(
                "Company OS runtime does not support device access renewal (HTTP {}); update or restart Company OS",
                status.as_u16()
            ),
            429 | 500..=599 => format!(
                "Company OS access renewal is temporarily unavailable (HTTP {}); try again once Company OS is ready",
                status.as_u16()
            ),
            _ => format!(
                "Company OS device access renewal was rejected (HTTP {})",
                status.as_u16()
            ),
        });
    }
    let exchange: Exchange = response
        .json()
        .await
        .map_err(|_| "Company OS returned an invalid access renewal".to_owned())?;
    if exchange.company_id != binding.company_id {
        return Err("Company OS returned access for a different company".into());
    }
    validate_principal_credential(&exchange.credential)?;
    Ok(exchange)
}

pub(super) async fn renew(binding: &CompanyOsBinding) -> Result<CompanyOsBinding, String> {
    let path = binding_path(binding)?;
    let exchange =
        signed_exchange(binding, &device_identity().await?, "principal-exchange").await?;
    let refreshed = CompanyOsBinding {
        principal_token: exchange.credential,
        ..binding.clone()
    };
    refreshed.verify().await?;
    replace_private_binding(&path, &binding.company_id, &refreshed.principal_token)?;
    Ok(refreshed)
}

pub(super) async fn desktop_agent(binding: &CompanyOsBinding) -> Result<CompanyOsBinding, String> {
    let auth_home = std::env::var_os("HSM_COMPANY_OS_AUTH_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".hsmii")))
        .ok_or_else(|| "Company OS private auth home is unavailable".to_owned())?;
    desktop_agent_with_identity_at(binding, &device_identity().await?, &auth_home).await
}

async fn desktop_agent_with_identity_at(
    binding: &CompanyOsBinding,
    identity: &DeviceIdentity,
    auth_home: &Path,
) -> Result<CompanyOsBinding, String> {
    let (task_binding, principal) = desktop_agent_with_identity(binding, identity).await?;
    cache_desktop_agent_binding(auth_home, &task_binding, &principal)?;
    Ok(task_binding)
}

async fn desktop_agent_with_identity(
    binding: &CompanyOsBinding,
    identity: &DeviceIdentity,
) -> Result<(CompanyOsBinding, String), String> {
    let exchange = signed_exchange(binding, identity, "desktop-agent-exchange").await?;
    let principal = exchange
        .principal
        .as_deref()
        .filter(|principal| !principal.trim().is_empty())
        .ok_or_else(|| "Company OS returned desktop task access without a principal".to_owned())?;
    if exchange.role.as_deref() == Some("worker")
        && exchange.scope.as_deref() == Some(super::TASK_SCOPE)
        && exchange
            .scopes
            .as_deref()
            .is_some_and(|scopes| scopes.len() == 1 && scopes[0] == super::TASK_SCOPE)
    {
        return Err("Update and restart Company OS: this runtime does not support desktop assignment access".into());
    }
    if exchange.role.as_deref() != Some("worker")
        || exchange.scope.as_deref() != Some(super::TASK_SCOPE)
        || !is_desktop_worker_scope_list(exchange.scopes.as_deref())
    {
        return Err("Company OS returned desktop access outside the task-only worker scope".into());
    }
    let principal = super::bounded_token("desktop task principal", principal)?;
    let task_binding = CompanyOsBinding {
        principal_token: exchange.credential,
        ..binding.clone()
    };
    let session = task_binding.verified_principal_session().await?;
    if session.principal != principal
        || session.role.as_deref() != Some("worker")
        || session.principal_kind.as_deref() != Some("company_agent")
    {
        return Err("Company OS returned a mismatched desktop task authorization".into());
    }
    Ok((task_binding, principal))
}

/// A protected sidecar cache, separate from the selected human binding. The
/// broker matches its non-secret principal to the admitted grant before use.
fn cache_desktop_agent_binding(
    auth_home: &Path,
    binding: &CompanyOsBinding,
    principal: &str,
) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let company = Uuid::parse_str(&binding.company_id)
        .map_err(|_| "Company OS desktop task cache has an invalid company".to_owned())?;
    let principal = super::bounded_token("desktop task principal", principal)?;
    validate_principal_credential(&binding.principal_token)?;
    let directory = auth_home.join("company-os-desktop-agents");
    match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("Company OS could not create its private desktop task cache".into()),
    }
    let metadata = std::fs::symlink_metadata(&directory)
        .map_err(|_| "Company OS desktop task cache cannot be inspected".to_owned())?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o777 != 0o700
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err("Company OS desktop task cache must be an owner-only private directory".into());
    }
    let temporary = directory.join(format!(".desktop-agent-{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| "Company OS could not save desktop task access".to_owned())?;
        write!(
            file,
            "HSM_COMPANY_ID={company}\nHSM_PRINCIPAL_TOKEN={}\nHSM_PRINCIPAL={principal}\n",
            binding.principal_token
        )
        .map_err(|_| "Company OS could not save desktop task access".to_owned())?;
        file.sync_all()
            .map_err(|_| "Company OS could not save desktop task access".to_owned())?;
        std::fs::rename(&temporary, directory.join(format!("{company}.env")))
            .map_err(|_| "Company OS could not save desktop task access".to_owned())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier, pkcs8::EncodePrivateKey};
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    const COMPANY: &str = "00000000-0000-4000-8000-000000000001";
    const TASK_PRINCIPAL: &str = "zeron-desktop-device-test";

    fn binding(api_base: String) -> CompanyOsBinding {
        CompanyOsBinding {
            api_base,
            company_id: COMPANY.into(),
            principal_token: "hsmp_human_membership".into(),
            api_bearer_token: "transport-bearer".into(),
            run_capability_verifying_key: vec![1; 32],
        }
    }

    fn identity() -> (DeviceIdentity, SigningKey) {
        let key = SigningKey::from_bytes(&[42; 32]);
        let identity = DeviceIdentity {
            schema: "hsm.company_os.device_identity.v1".into(),
            device_id: "00000000-0000-4000-8000-000000000002".into(),
            private_key_pkcs8_base64: STANDARD.encode(key.to_pkcs8_der().unwrap().as_bytes()),
        };
        (identity, key)
    }

    async fn server(
        exchange: Value,
        session_principal: &str,
    ) -> (
        CompanyOsBinding,
        mpsc::Receiver<String>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel(2);
        let responses = [
            exchange,
            json!({
                "company_id": COMPANY,
                "principal": session_principal,
                "principal_kind": "company_agent",
                "role": "worker"
            }),
        ];
        let task = tokio::spawn(async move {
            for response in responses {
                let accepted =
                    tokio::time::timeout(Duration::from_secs(2), listener.accept()).await;
                let Ok(Ok((mut stream, _))) = accepted else {
                    break;
                };
                let mut bytes = Vec::new();
                loop {
                    let mut buffer = [0; 4096];
                    let count = stream.read(&mut buffer).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.windows(4).any(|part| part == b"\r\n\r\n") {
                        break;
                    }
                }
                tx.send(String::from_utf8(bytes).unwrap()).await.unwrap();
                let body = serde_json::to_vec(&response).unwrap();
                stream.write_all(format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()
                ).as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        (binding(api_base), rx, task)
    }

    fn exchange(scope: &str) -> Value {
        json!({
            "company_id": COMPANY,
            "credential": "hsmp_task_worker",
            "principal": TASK_PRINCIPAL,
            "role": "worker",
            "scope": scope,
            "scopes": [scope, "company_os:assignments"],
            "expires_at": "2099-01-01T00:00:00Z"
        })
    }

    fn header<'a>(request: &'a str, name: &str) -> &'a str {
        request
            .lines()
            .find_map(|line| {
                let (candidate, value) = line.split_once(':')?;
                candidate.eq_ignore_ascii_case(name).then_some(value.trim())
            })
            .expect("required HTTP header")
    }

    async fn refused_exchange(status: u16) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let binding = binding(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                let mut buffer = [0; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            // Untrusted response bodies must not expose credential material.
            let body = r#"{"error":"hsmp_private_server_detail"}"#;
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Refused\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err(),
                "a refused device exchange must not retry authorization"
            );
        });
        let error = signed_exchange(&binding, &identity().0, "desktop-agent-exchange")
            .await
            .err()
            .expect("the exchange must fail");
        server.await.unwrap();
        assert!(!error.contains("hsmp_private_server_detail"));
        assert_eq!(binding.principal_token, "hsmp_human_membership");
        error
    }

    #[tokio::test]
    async fn keychain_process_timeout_kills_and_reaps_the_owned_child() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("keychain.pid");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"echo $$ > "$1"; exec /bin/sleep 30"#,
                "keychain-fixture",
            ])
            .arg(&pid_file);
        let error = keychain_output(command, Duration::from_millis(500))
            .await
            .err()
            .expect("a hung keychain command must finish within its budget");
        assert!(error.contains("temporarily unavailable"));
        let pid = std::fs::read_to_string(pid_file)
            .expect("the external CLI fixture must start before its timeout");
        let pid: libc::pid_t = pid.trim().parse().unwrap();
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "timed-out keychain child must be reaped"
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }

    #[tokio::test]
    async fn cancelled_keychain_lookup_kills_its_guarded_external_child() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("cancelled-keychain.pid");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"echo $$ > "$1"; exec /bin/sleep 30"#,
                "keychain-fixture",
            ])
            .arg(&pid_file);
        let lookup = tokio::spawn(keychain_output(command, Duration::from_secs(3)));
        let pid = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&pid_file) {
                    break pid.trim().parse::<libc::pid_t>().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        lookup.abort();
        assert!(
            lookup.await.unwrap_err().is_cancelled(),
            "the fixture lookup task must be owned and joined"
        );
        let pid = pid.expect("the external fixture must start");
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if unsafe { libc::kill(pid, 0) } == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dropping lookup must kill and reap its guarded child");
    }

    #[tokio::test]
    async fn keychain_process_returns_only_bounded_successful_stdout() {
        let mut success = Command::new("/bin/sh");
        success.args(["-c", "printf synthetic-keychain-result"]);
        assert_eq!(
            keychain_output(success, Duration::from_secs(3))
                .await
                .unwrap(),
            b"synthetic-keychain-result"
        );
        let mut refused = Command::new("/bin/sh");
        refused.args(["-c", "printf private-stderr >&2; exit 1"]);
        assert_eq!(
            keychain_output(refused, Duration::from_secs(3))
                .await
                .unwrap_err(),
            "Company OS device key is unavailable"
        );
    }

    #[tokio::test]
    async fn device_exchange_authorization_denial_remains_final() {
        for status in [401, 403] {
            assert_eq!(
                refused_exchange(status).await,
                "This device is no longer authorized for the selected company",
                "HTTP {status} must remain an authorization refusal"
            );
        }
    }

    #[tokio::test]
    async fn device_exchange_old_runtime_requests_an_update() {
        for status in [404, 405] {
            let error = refused_exchange(status).await;
            assert!(
                error.contains("update or restart Company OS")
                    && error.contains(&format!("HTTP {status}")),
                "a missing exchange route requires a runtime update: {error}"
            );
        }
    }

    #[tokio::test]
    async fn device_exchange_server_failure_does_not_sign_the_user_out() {
        for status in [429, 500, 503] {
            let error = refused_exchange(status).await;
            assert!(
                error.contains("temporarily unavailable")
                    && error.contains(&format!("HTTP {status}")),
                "a runtime failure is not a revoked device: {error}"
            );
        }
    }

    #[tokio::test]
    async fn device_exchange_connection_failure_keeps_device_authorization() {
        let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let binding = binding(format!("http://{}", reserved.local_addr().unwrap()));
        drop(reserved);
        let error = signed_exchange(&binding, &identity().0, "desktop-agent-exchange")
            .await
            .err()
            .expect("an unavailable runtime must fail renewal");
        assert!(
            error.contains("temporarily unavailable") && error.contains("runtime connection"),
            "connection failure should preserve the authorized device: {error}"
        );
    }

    #[tokio::test]
    async fn desktop_task_exchange_reports_an_old_runtime_without_caching_authority() {
        let mut response = exchange("company_os:tasks");
        response["scopes"] = json!(["company_os:tasks"]);
        let (binding, _requests, server) = server(response, TASK_PRINCIPAL).await;
        let auth_home = tempfile::tempdir().unwrap();
        let error = desktop_agent_with_identity_at(&binding, &identity().0, auth_home.path())
            .await
            .err()
            .expect("old runtime must refuse incomplete worker authority");
        server.await.unwrap();
        assert!(
            error.contains("Update and restart Company OS") && error.contains("assignment"),
            "runtime incompatibility must explain the repair: {error}"
        );
        assert!(
            !auth_home.path().join("company-os-desktop-agents").exists(),
            "incompatible authority must never enter the protected cache"
        );
        assert_eq!(binding.principal_token, "hsmp_human_membership");
    }

    #[tokio::test]
    async fn desktop_task_exchange_keeps_human_binding_and_signs_the_exact_route() {
        let (binding, mut requests, server) =
            server(exchange("company_os:tasks"), TASK_PRINCIPAL).await;
        let (identity, key) = identity();
        let auth_home = tempfile::tempdir().unwrap();
        let task_binding = desktop_agent_with_identity_at(&binding, &identity, auth_home.path())
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(binding.principal_token, "hsmp_human_membership");
        assert_eq!(task_binding.principal_token, "hsmp_task_worker");
        let cached = std::fs::read_to_string(
            auth_home
                .path()
                .join("company-os-desktop-agents")
                .join(format!("{COMPANY}.env")),
        )
        .unwrap();
        assert!(cached.contains(&format!("HSM_PRINCIPAL={TASK_PRINCIPAL}\n")));
        assert!(cached.contains("HSM_PRINCIPAL_TOKEN=hsmp_task_worker\n"));
        assert_eq!(task_binding.company_id, binding.company_id);
        assert_eq!(
            task_binding.run_capability_verifying_key,
            binding.run_capability_verifying_key
        );
        let request = requests.recv().await.unwrap();
        let endpoint =
            format!("/api/company/companies/{COMPANY}/human-access/desktop-agent-exchange");
        assert!(request.starts_with(&format!("POST {endpoint} HTTP/1.1\r\n")));
        assert_eq!(
            request.split_once("\r\n\r\n").unwrap().1,
            "",
            "device exchange has an empty body"
        );
        assert_eq!(header(&request, "authorization"), "Bearer transport-bearer");
        assert!(
            !request
                .to_ascii_lowercase()
                .contains("x-hsm-principal-token:")
        );
        let proof = format!(
            "hsm.company_os.device_request.v1\n{}\n{}\n{}\nPOST\n{endpoint}\n{:x}",
            header(&request, "x-hsm-device-id"),
            header(&request, "x-hsm-device-timestamp"),
            header(&request, "x-hsm-device-nonce"),
            Sha256::digest(b"")
        );
        let signature = Signature::from_slice(
            &STANDARD
                .decode(header(&request, "x-hsm-device-signature"))
                .unwrap(),
        )
        .unwrap();
        key.verifying_key()
            .verify(proof.as_bytes(), &signature)
            .unwrap();
        let verify = requests.recv().await.unwrap();
        assert!(verify.starts_with(&format!(
            "GET /api/company/companies/{COMPANY}/work-packages/principal-session "
        )));
        assert_eq!(header(&verify, "x-hsm-principal-token"), "hsmp_task_worker");
    }

    #[test]
    fn desktop_worker_scope_list_is_exactly_tasks_and_assignments() {
        let accepts = |scopes: &[&str]| {
            let owned: Vec<String> = scopes.iter().map(|scope| scope.to_string()).collect();
            is_desktop_worker_scope_list(Some(owned.as_slice()))
        };
        assert!(accepts(&["company_os:assignments", "company_os:tasks"]));
        assert!(!accepts(&[
            "company_os:tasks",
            "company_os:assignments",
            "company_os:*"
        ]));
        assert!(!accepts(&["company_os:tasks"]));
        assert!(!is_desktop_worker_scope_list(None));
    }

    #[tokio::test]
    async fn desktop_task_exchange_refuses_widened_scope() {
        let (binding, _requests, server) = server(exchange("company_os:*"), TASK_PRINCIPAL).await;
        let auth_home = tempfile::tempdir().unwrap();
        let result =
            desktop_agent_with_identity_at(&binding, &identity().0, auth_home.path()).await;
        server.await.unwrap();
        assert!(
            result.is_err(),
            "a worker exchange must never widen the task-only scope"
        );
        assert_eq!(binding.principal_token, "hsmp_human_membership");
        assert_eq!(
            std::fs::read_dir(auth_home.path()).unwrap().count(),
            0,
            "refused task access must not create a credential cache"
        );
    }

    #[tokio::test]
    async fn desktop_task_exchange_refuses_a_different_verified_principal() {
        let (binding, _requests, server) =
            server(exchange("company_os:tasks"), "different-worker").await;
        let auth_home = tempfile::tempdir().unwrap();
        let result =
            desktop_agent_with_identity_at(&binding, &identity().0, auth_home.path()).await;
        server.await.unwrap();
        assert!(
            result.is_err(),
            "exchange identity must match the server-verified worker"
        );
        assert_eq!(std::fs::read_dir(auth_home.path()).unwrap().count(), 0);
    }

    #[test]
    fn desktop_task_cache_is_private_and_preserves_selected_human_access() {
        use std::os::unix::fs::PermissionsExt;

        let auth_home = tempfile::tempdir().unwrap();
        let human = auth_home.path().join("human.env");
        let selected = auth_home.path().join("company-os-active-company.env");
        std::fs::write(&human, "HSM_PRINCIPAL_TOKEN=hsmp_human\n").unwrap();
        std::fs::write(&selected, format!("HSM_COMPANY_ID={COMPANY}\n")).unwrap();
        let mut task_binding = binding("http://127.0.0.1".into());
        task_binding.principal_token = "hsmp_task_worker".into();
        cache_desktop_agent_binding(auth_home.path(), &task_binding, TASK_PRINCIPAL).unwrap();
        let cache_directory = auth_home.path().join("company-os-desktop-agents");
        let cached = cache_directory.join(format!("{COMPANY}.env"));
        assert_eq!(
            std::fs::read_to_string(&cached).unwrap(),
            format!(
                "HSM_COMPANY_ID={COMPANY}\nHSM_PRINCIPAL_TOKEN=hsmp_task_worker\nHSM_PRINCIPAL={TASK_PRINCIPAL}\n"
            )
        );
        assert_eq!(
            std::fs::metadata(&cached).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&cache_directory)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::read_to_string(&human).unwrap(),
            "HSM_PRINCIPAL_TOKEN=hsmp_human\n"
        );
        assert_eq!(
            std::fs::read_to_string(&selected).unwrap(),
            format!("HSM_COMPANY_ID={COMPANY}\n")
        );
        task_binding.principal_token = "hsmp_renewed_task_worker".into();
        cache_desktop_agent_binding(auth_home.path(), &task_binding, TASK_PRINCIPAL).unwrap();
        assert!(
            std::fs::read_to_string(&cached)
                .unwrap()
                .contains("hsmp_renewed_task_worker\n")
        );
        assert_eq!(
            std::fs::read_dir(cache_directory).unwrap().count(),
            1,
            "atomic write leaves no temporary credentials"
        );
    }

    #[test]
    fn desktop_task_cache_refuses_a_symlink_directory() {
        let auth_home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path(),
            auth_home.path().join("company-os-desktop-agents"),
        )
        .unwrap();
        let mut binding = binding("http://127.0.0.1".into());
        binding.principal_token = "hsmp_task_worker".into();
        assert!(cache_desktop_agent_binding(auth_home.path(), &binding, TASK_PRINCIPAL).is_err());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }
}
