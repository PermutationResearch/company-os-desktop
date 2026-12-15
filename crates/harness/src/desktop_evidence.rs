//! Compatibility for Company servers with the authenticated observation API
//! but no grant-only endpoint. One private socket per admitted run. The host
//! keeps the original principal, fixes the endpoint and checks the model.
use crate::company_auth::{CompanyOsBinding, CompanyOsRuntimeGrant};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

pub(crate) async fn serve_once(
    listener: UnixListener,
    binding: CompanyOsBinding,
    grant: CompanyOsRuntimeGrant,
) -> anyhow::Result<()> {
    let (mut stream, _) = listener.accept().await?;
    let mut bytes = Vec::new();
    (&mut stream).take(65537).read_to_end(&mut bytes).await?;
    anyhow::ensure!(bytes.len() <= 65536, "Oversized provider report");
    let payload: Value = serde_json::from_slice(&bytes)?;
    let report = &payload["report"];
    anyhow::ensure!(
        binding.company_id == grant.company_id
            && grant
                .scopes
                .split(',')
                .any(|s| s == "company_os:provider_evidence")
            && grant.expires_at_unix
                > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64
            && payload["runId"] == grant.run_id
            && report["harness"] == grant.provider
            && report["model"] == grant.host_model_binding.effective_model,
        "Provider evidence does not match the verified run"
    );
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?
        .post(format!(
            "{}/api/company/companies/{}/intelligence/resilience/provider-observations",
            binding.api_base, binding.company_id
        ))
        .bearer_auth(&binding.api_bearer_token)
        .header("x-hsm-principal-token", &binding.principal_token)
        .header("x-hsm-principal-company-id", &binding.company_id)
        .json(&payload)
        .send()
        .await?;
    let result = if response.status().is_success() {
        let receipt: Value = response.json().await?;
        anyhow::ensure!(
            receipt["record"]["runId"] == grant.run_id,
            "Unmatched observation receipt"
        );
        receipt
    } else {
        json!({"refused":response.status().as_u16()})
    };
    stream.write_all(&serde_json::to_vec(&result)?).await?;
    stream.shutdown().await?;
    Ok(())
}
