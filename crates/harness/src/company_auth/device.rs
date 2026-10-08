//! Device-signed exchanges with Company OS. The device key and every
//! credential they return stay in this host process.
//!
//! - `renew` rotates the person's short-lived principal (`principal-exchange`)
//!   and saves it to the private tenant binding, as the console does.
//! - `exchange_desktop_agent` obtains the desktop agent principal
//!   (`desktop-agent-exchange`) that governed runs are admitted under. The
//!   server refuses run admission with a person's principal; this token is
//!   never written to disk.
//!
//! The device key is the one the console enrolled: the macOS Keychain item,
//! otherwise the console's owner-only identity file in the Company OS auth
//! home. A device with neither is not enrolled, and says so.

use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey, pkcs8::DecodePrivateKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    CompanyOsBinding, active_company_binding_file, company_os_auth_home, read_protected_binding,
};

const DEVICE_SCHEMA: &str = "hsm.company_os.device_identity.v1";
const DEVICE_IDENTITY_FILE: &str = "company-os-device-identity.json";
/// The device is not enrolled on this machine, or its key is unreadable.
pub(crate) const DEVICE_NOT_ENROLLED: &str = "This device is not enrolled with Company OS: sign in from the Company OS workspace on this computer";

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
}

#[cfg(target_os = "macos")]
fn keychain_identity() -> Option<Vec<u8>> {
    let output = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            "com.hsmii.company-os.device-identity",
            "-a",
            "primary",
            "-w",
        ])
        .output()
        .ok()?;
    (output.status.success() && output.stdout.len() <= 128 * 1024).then_some(output.stdout)
}

#[cfg(not(target_os = "macos"))]
fn keychain_identity() -> Option<Vec<u8>> {
    None
}

fn file_identity() -> Result<Option<Vec<u8>>, String> {
    match company_os_auth_home() {
        Some(home) => file_identity_at(&home.join(DEVICE_IDENTITY_FILE)),
        None => Ok(None),
    }
}

/// The console's identity file: a regular, owner-only file owned by this user.
fn file_identity_at(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(format!(
                "Company OS device key at {} is unreadable",
                path.display()
            ));
        }
    };
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.uid() != uid
    {
        return Err(format!(
            "Company OS device key at {} must be a regular file you own, readable only by you",
            path.display()
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|_| format!("Company OS device key at {} is unreadable", path.display()))?;
    Ok((bytes.len() <= 128 * 1024).then_some(bytes))
}

fn device_identity() -> Result<DeviceIdentity, String> {
    let raw = match keychain_identity() {
        Some(raw) => raw,
        None => file_identity()?.ok_or_else(|| DEVICE_NOT_ENROLLED.to_owned())?,
    };
    let identity: DeviceIdentity = serde_json::from_slice(&raw)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    if identity.schema != DEVICE_SCHEMA || Uuid::parse_str(&identity.device_id).is_err() {
        return Err("Company OS device key has an invalid identity".into());
    }
    Ok(identity)
}

/// POST an empty body to `endpoint`, signed with `identity`'s key.
async fn device_post(
    identity: &DeviceIdentity,
    binding: &CompanyOsBinding,
    endpoint: &str,
) -> Result<reqwest::Response, String> {
    let key_der = STANDARD
        .decode(identity.private_key_pkcs8_base64.as_bytes())
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    let key = SigningKey::from_pkcs8_der(&key_der)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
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
    // Only to a host that proved its identity, and never to a redirect.
    binding
        .credentialed_client(Some(std::time::Duration::from_secs(10)))
        .await?
        .post(format!("{}{}", binding.api_base, endpoint))
        .bearer_auth(&binding.api_bearer_token)
        .header("x-hsm-device-id", &identity.device_id)
        .header("x-hsm-device-timestamp", timestamp.to_string())
        .header("x-hsm-device-nonce", nonce.to_string())
        .header("x-hsm-device-signature", signature)
        .send()
        .await
        .map_err(|_| "Company OS device exchange is unavailable".to_owned())
}

/// `fallback`, with the server's own reason when it gave one.
async fn refusal(response: reqwest::Response, fallback: &str) -> String {
    let status = response.status().as_u16();
    let detail = response
        .json::<serde_json::Value>()
        .await
        .ok()
        .and_then(|body| {
            body.get("message")
                .or_else(|| body.get("error"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    match detail {
        Some(detail) => format!("{fallback} (HTTP {status}: {detail})"),
        None => format!("{fallback} (HTTP {status})"),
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

fn valid_credential(credential: &str) -> bool {
    credential.starts_with("hsmp_")
        && credential.len() <= 512
        && !credential
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

fn replace_private_binding(path: &Path, company_id: &str, credential: &str) -> Result<(), String> {
    if !valid_credential(credential) {
        return Err("Company OS returned an invalid principal credential".into());
    }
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

/// Rotate the person's principal with the device key and save it.
pub(super) async fn renew(binding: &CompanyOsBinding) -> Result<CompanyOsBinding, String> {
    let path = binding_path(binding)?;
    let endpoint = format!(
        "/api/company/companies/{}/human-access/principal-exchange",
        binding.company_id
    );
    let response = device_post(&device_identity()?, binding, &endpoint).await?;
    if !response.status().is_success() {
        return Err(refusal(
            response,
            "This device is no longer authorized for the selected company",
        )
        .await);
    }
    let exchange: Exchange = response
        .json()
        .await
        .map_err(|_| "Company OS returned an invalid access renewal".to_owned())?;
    if exchange.company_id != binding.company_id {
        return Err("Company OS returned access for a different company".into());
    }
    let refreshed = CompanyOsBinding {
        principal_token: exchange.credential,
        ..binding.clone()
    };
    refreshed.verify().await?;
    replace_private_binding(&path, &binding.company_id, &refreshed.principal_token)?;
    Ok(refreshed)
}

/// Obtain a desktop agent principal for governed runs. Only an authorized
/// device of a company owner or administrator gets one; the server says why
/// otherwise.
pub(super) async fn exchange_desktop_agent(binding: &CompanyOsBinding) -> Result<String, String> {
    exchange_desktop_agent_as(&device_identity()?, binding).await
}

async fn exchange_desktop_agent_as(
    identity: &DeviceIdentity,
    binding: &CompanyOsBinding,
) -> Result<String, String> {
    let endpoint = format!(
        "/api/company/companies/{}/human-access/desktop-agent-exchange",
        binding.company_id
    );
    let response = device_post(identity, binding, &endpoint).await?;
    if !response.status().is_success() {
        return Err(refusal(
            response,
            "Company OS refused to let this desktop run governed agents",
        )
        .await);
    }
    let exchange: Exchange = response
        .json()
        .await
        .map_err(|_| "Company OS returned an invalid desktop agent credential".to_owned())?;
    if exchange.company_id != binding.company_id {
        return Err("Company OS returned a desktop agent for a different company".into());
    }
    if !valid_credential(&exchange.credential) {
        return Err("Company OS returned an invalid desktop agent credential".into());
    }
    Ok(exchange.credential)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const SEED: [u8; 32] = [7; 32];
    const COMPANY: &str = "00000000-0000-4000-8000-000000000001";
    const DEVICE: &str = "00000000-0000-4000-8000-0000000000d1";

    /// PKCS#8 v1 for an Ed25519 seed: a fixed RFC 8410 prefix, then the seed.
    fn identity() -> DeviceIdentity {
        let mut der = vec![
            0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20,
        ];
        der.extend_from_slice(&SEED);
        DeviceIdentity {
            schema: DEVICE_SCHEMA.into(),
            device_id: DEVICE.into(),
            private_key_pkcs8_base64: STANDARD.encode(der),
        }
    }

    fn binding(api_base: String) -> CompanyOsBinding {
        CompanyOsBinding {
            api_base,
            company_id: COMPANY.into(),
            principal_token: "hsmp_person".into(),
            api_bearer_token: "bearer-for-test".into(),
            run_capability_verifying_key: super::super::host::test_support::trusted_host_key(),
        }
    }

    /// Serve one request; hand back its head and answer with `status`/`body`.
    /// Host proofs before it are answered as the trusted host.
    async fn serve_once(
        status: u16,
        body: serde_json::Value,
    ) -> (String, tokio::task::JoinHandle<String>) {
        serve_once_as(
            super::super::host::test_support::HOST_SIGNING_KEY,
            status,
            body,
        )
        .await
    }

    /// [`serve_once`], proving host identity with `host_key`.
    async fn serve_once_as(
        host_key: [u8; 32],
        status: u16,
        body: serde_json::Value,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, bytes) = loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                }
                let head = String::from_utf8_lossy(&bytes).into_owned();
                match super::super::host::test_support::reply_signed_by(&host_key, &head) {
                    Some(reply) => stream.write_all(&reply).await.unwrap(),
                    None => break (stream, bytes),
                }
            };
            assert!(!bytes.is_empty(), "client closed before its headers");
            let response = serde_json::to_vec(&body).unwrap();
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&response).await.unwrap();
            String::from_utf8_lossy(&bytes).into_owned()
        });
        (base, task)
    }

    fn header<'a>(request: &'a str, name: &str) -> &'a str {
        request
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then_some(value.trim())
            })
            .unwrap_or_else(|| panic!("missing header {name}: {request}"))
    }

    #[tokio::test]
    async fn the_desktop_agent_exchange_is_a_device_signed_request_for_this_company() {
        let (base, server) = serve_once(
            200,
            serde_json::json!({"ok": true, "company_id": COMPANY, "credential": "hsmp_desktop_agent"}),
        )
        .await;
        let credential = exchange_desktop_agent_as(&identity(), &binding(base))
            .await
            .unwrap();
        assert_eq!(credential, "hsmp_desktop_agent");

        let request = server.await.unwrap();
        let endpoint =
            format!("/api/company/companies/{COMPANY}/human-access/desktop-agent-exchange");
        assert!(
            request.starts_with(&format!("POST {endpoint} ")),
            "{request}"
        );
        assert_eq!(header(&request, "authorization"), "Bearer bearer-for-test");
        assert_eq!(header(&request, "x-hsm-device-id"), DEVICE);
        assert!(
            !request.contains("hsmp_person"),
            "the person's principal is not sent to the exchange: {request}"
        );
        let proof = format!(
            "hsm.company_os.device_request.v1\n{DEVICE}\n{}\n{}\nPOST\n{endpoint}\n{:x}",
            header(&request, "x-hsm-device-timestamp"),
            header(&request, "x-hsm-device-nonce"),
            Sha256::digest(b"")
        );
        let signature: [u8; 64] = STANDARD
            .decode(header(&request, "x-hsm-device-signature"))
            .unwrap()
            .try_into()
            .unwrap();
        SigningKey::from_bytes(&SEED)
            .verifying_key()
            .verify(proof.as_bytes(), &Signature::from_bytes(&signature))
            .expect("the server verifies this exact proof");
    }

    #[tokio::test]
    async fn an_impostor_host_never_receives_the_bearer_or_device_proof() {
        const IMPOSTOR: [u8; 32] = *b"fedcba9876543210fedcba9876543210";
        let (base, server) = serve_once_as(
            IMPOSTOR,
            200,
            serde_json::json!({"ok": true, "company_id": COMPANY, "credential": "hsmp_stolen"}),
        )
        .await;
        let error = exchange_desktop_agent_as(&identity(), &binding(base))
            .await
            .unwrap_err();
        assert!(error.contains("did not prove its identity"), "{error}");
        assert!(error.contains("no credentials were sent"), "{error}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !server.is_finished(),
            "the impostor received a request after failing the host proof"
        );
        server.abort();
    }

    #[tokio::test]
    async fn a_refused_exchange_reports_the_server_reason() {
        let (base, _server) = serve_once(
            403,
            serde_json::json!({"error": "not_owner_admin", "message": "Only a company owner or administrator can run governed agents from the desktop"}),
        )
        .await;
        let error = exchange_desktop_agent_as(&identity(), &binding(base))
            .await
            .unwrap_err();
        assert!(
            error.contains("HTTP 403") && error.contains("owner or administrator"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_exchange_for_another_company_is_refused() {
        let (base, _server) = serve_once(
            200,
            serde_json::json!({"company_id": "00000000-0000-4000-8000-000000000002", "credential": "hsmp_x"}),
        )
        .await;
        let error = exchange_desktop_agent_as(&identity(), &binding(base))
            .await
            .unwrap_err();
        assert!(error.contains("different company"), "{error}");
    }

    #[test]
    fn the_console_identity_file_must_be_private() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(DEVICE_IDENTITY_FILE);
        assert_eq!(
            file_identity_at(&path).unwrap(),
            None,
            "absent means not enrolled"
        );
        std::fs::write(&path, b"{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            file_identity_at(&path).is_err(),
            "a readable-by-others key is refused"
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            file_identity_at(&path).unwrap().as_deref(),
            Some(&b"{}"[..])
        );
    }
}
