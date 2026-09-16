//! Authenticated, company-bound read. The renderer cannot select a host or
//! executable; all native actions remain behind Company OS policy and receipts.
use super::CompanySurfacesClient;
use zeron_rpc::{COMPANY_DESKTOP_CONTROL_SCHEMA, CompanyDesktopControlStatus};

pub(super) async fn read(
    client: &CompanySurfacesClient,
) -> Result<CompanyDesktopControlStatus, String> {
    let value = client.get("desktop/local-status").await?;
    let mut status: CompanyDesktopControlStatus = serde_json::from_value(value)
        .map_err(|_| "Company OS returned invalid computer-control status".to_owned())?;
    if status.schema != COMPANY_DESKTOP_CONTROL_SCHEMA
        || status.company_id != client.config.company_id
    {
        return Err("Computer-control status did not match this company".into());
    }
    // Do not forward subprocess diagnostics, local command paths or arbitrary
    // fields from the helper across the public desktop boundary.
    status.error = status.error.map(|_| "The local controller did not answer. Check that it is running on this Mac, then refresh.".into());
    status.allowed_bundle_ids.retain(|id| {
        !id.is_empty()
            && id.len() <= 255
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    });
    status.allowed_bundle_ids.truncate(128);
    if let Some(adapter) = &mut status.adapter {
        adapter.adapter_id = company_os_viewport::sanitize_public_text(&adapter.adapter_id);
        adapter.platform = company_os_viewport::sanitize_public_text(&adapter.platform);
        adapter.status = company_os_viewport::sanitize_public_text(&adapter.status);
        adapter
            .capabilities
            .retain(|capability| matches!(capability.as_str(), "observe" | "computer"));
    }
    Ok(status)
}

#[cfg(test)]
mod tests;
