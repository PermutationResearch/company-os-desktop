//! Renew the selected company's short-lived principal from this Mac's
//! authorized device key. The key and principal stay in the host process.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
}

fn device_identity() -> Result<DeviceIdentity, String> {
    let output = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            "com.hsmii.company-os.device-identity",
            "-a",
            "primary",
            "-w",
        ])
        .output()
        .map_err(|_| "Company OS device key is unavailable".to_owned())?;
    if !output.status.success() || output.stdout.len() > 128 * 1024 {
        return Err("Company OS device key is unavailable".into());
    }
    let identity: DeviceIdentity = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    if identity.schema != "hsm.company_os.device_identity.v1"
        || Uuid::parse_str(&identity.device_id).is_err()
    {
        return Err("Company OS device key has an invalid identity".into());
    }
    Ok(identity)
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

fn replace_private_binding(path: &Path, company_id: &str, credential: &str) -> Result<(), String> {
    if !credential.starts_with("hsmp_")
        || credential.len() > 512
        || credential
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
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

pub(super) async fn renew(binding: &CompanyOsBinding) -> Result<CompanyOsBinding, String> {
    let path = binding_path(binding)?;
    let identity = device_identity()?;
    let key_der = STANDARD
        .decode(identity.private_key_pkcs8_base64.as_bytes())
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    let key = SigningKey::from_pkcs8_der(&key_der)
        .map_err(|_| "Company OS device key has an invalid format".to_owned())?;
    let endpoint = format!(
        "/api/company/companies/{}/human-access/principal-exchange",
        binding.company_id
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
        .map_err(|_| "Company OS access renewal is unavailable".to_owned())?;
    if !response.status().is_success() {
        return Err("This device is no longer authorized for the selected company".into());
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
