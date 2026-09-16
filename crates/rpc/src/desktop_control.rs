//! Public computer-control status. Credentials, executable paths, and screenshots
//! are deliberately absent from this read-only projection.
use serde::{Deserialize, Serialize};

pub const COMPANY_DESKTOP_CONTROL_SCHEMA: &str = "hsm.company_os.desktop_local_status.v1";

#[derive(Debug, Deserialize, Serialize)]
pub struct CompanyDesktopControlStatus {
    pub schema: String,
    pub company_id: String,
    pub configured: bool,
    /// Missing evidence from an older backend is never authority.
    #[serde(default)]
    pub authorized_for_principal: bool,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub allowed_bundle_ids: Vec<String>,
    pub adapter: Option<DesktopControlAdapter>,
    pub native: Option<DesktopControlNativeStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DesktopControlAdapter {
    pub adapter_id: String,
    pub platform: String,
    pub status: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DesktopControlNativeStatus {
    pub status: String,
    pub platform: String,
    pub permissions: DesktopControlPermissions,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DesktopControlPermissions {
    pub accessibility: bool,
    pub screen_recording: bool,
}
