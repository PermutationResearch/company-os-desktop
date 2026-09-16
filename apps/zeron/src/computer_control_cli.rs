//! Explicit macOS permission setup, launched through the installed app identity.

use anyhow::{Context, bail};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

pub async fn request_permissions() -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("Computer control requires macOS 14 or newer");
    }
    // Resolve only the bundled helper; CLI arguments cannot select an executable.
    let executable = std::env::current_exe()?;
    let contents = executable
        .parent()
        .and_then(std::path::Path::parent)
        .context("Installed Company OS app path unavailable")?;
    if contents.file_name() != Some(std::ffi::OsStr::new("Contents")) {
        bail!("Request permissions from the installed Company OS.app");
    }
    let helper = contents.join("Helpers/company-os-desktop-control");
    if !helper.is_file() {
        bail!("Computer-control helper is not installed");
    }
    let mut child = tokio::process::Command::new(helper)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().context("Helper stdin unavailable")?;
    input.write_all(b"{\"schema\":\"hsm.company_os.desktop_native.v1\",\"operation\":\"request_permissions\",\"allowed_bundle_ids\":[\"com.apple.TextEdit\"]}\n").await?;
    drop(input);
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), child.wait_with_output())
        .await
        .context("macOS permission request timed out; check System Settings")??;
    if !output.status.success() {
        bail!("macOS permission helper failed");
    }
    let health: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    // Useful for Finder/LaunchServices launches, which have no visible terminal.
    let logs = super::dirs_data_dir().join("logs");
    std::fs::create_dir_all(&logs)?;
    std::fs::write(
        logs.join("computer-control-permissions.json"),
        serde_json::to_vec_pretty(&health)?,
    )?;
    println!("{}", serde_json::to_string(&health)?);
    Ok(())
}
