//! The production registry and ListHarnesses RPC must offer Codex on Windows
//! exactly when the Company OS provider broker is configured: every provider
//! runs through it, so an npm Codex on PATH is not enough by itself.
#![cfg(windows)]

use zeron_engine::{EngineCore, registry::default_registry};
use zeron_proto::HarnessId;

#[tokio::test]
async fn catalog_child() {
    let Ok(expected) = std::env::var("CODEX_CATALOG_PROBE") else {
        return;
    };
    let expected = expected == "offered";
    let dir = tempfile::tempdir().unwrap();
    let core = EngineCore::assemble(
        dir.path(),
        default_registry().into(),
        HarnessId::Codex,
        None,
    )
    .expect("assemble isolated engine");
    let client = zeron_rpc::memory_client(core.rpc_service());
    let catalog = client
        .call(zeron_rpc::methods::LIST_HARNESSES, serde_json::json!({}))
        .await
        .unwrap();
    let codex = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "codex")
        .expect("Codex must be registered");
    assert_eq!(codex["installed"], expected, "catalog: {catalog}");
    assert_eq!(
        codex["enabled"], expected,
        "composer requires both flags: {catalog}"
    );
    println!("Codex RPC descriptor: {codex}");
}

/// `npm i -g @openai/codex` leaves a `codex.cmd` shim on PATH. Alone it must
/// not put Codex in the composer, since no governed run could start.
#[test]
fn npm_codex_without_a_broker_is_not_offered() {
    probe_catalog("absent", None);
}

#[test]
fn npm_codex_with_a_broker_is_offered_by_production_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let broker = dir.path().join("company-os-provider-broker");
    std::fs::write(&broker, b"broker").unwrap();
    probe_catalog("offered", Some(&broker));
}

fn probe_catalog(expected: &str, broker: Option<&std::path::Path>) {
    let dir = tempfile::tempdir().unwrap();
    let prefix = dir.path().join("Node Current");
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::write(prefix.join("codex.cmd"), b"npm shim").unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "catalog_child", "--nocapture"]);
    for key in [
        "HOME",
        "USERPROFILE",
        "FNM_DIR",
        "FNM_MULTISHELL_PATH",
        "LOCALAPPDATA",
        "VOLTA_HOME",
        "PNPM_HOME",
        "APPDATA",
        "CODEX_EXECUTABLE",
        "HSMII_HOME",
        "COMPANY_OS_PROVIDER_BROKER_EXECUTABLE",
    ] {
        command.env_remove(key);
    }
    if let Some(broker) = broker {
        command.env("COMPANY_OS_PROVIDER_BROKER_EXECUTABLE", broker);
    }
    let output = command
        .env("PATH", &prefix)
        .env("NVM_SYMLINK", &prefix)
        .env("CODEX_CATALOG_PROBE", expected)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
