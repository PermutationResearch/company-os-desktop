#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

fn fake_launchctl(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let launchctl = bin.join("launchctl");
    std::fs::write(
        &launchctl,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$TEST_LAUNCHCTL_LOG\"\nif [ \"$1\" = print ]; then\n  if [ \"$TEST_LAUNCHCTL_RUNNING\" = 1 ]; then\n    echo 'state = running'\n  else\n    exit 3\n  fi\nfi\n",
    )
    .unwrap();
    std::fs::set_permissions(&launchctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn desktop(dir: &Path, bin: &Path, running: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_company-os-desktop"));
    command
        .env("HOME", dir)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("TEST_LAUNCHCTL_LOG", dir.join("launchctl.log"))
        .env("TEST_LAUNCHCTL_RUNNING", if running { "1" } else { "0" });
    command
}

#[test]
fn repeat_install_preserves_a_running_service_and_keeps_its_token_private() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_launchctl(dir.path());
    let token = "test-edge-bearer";
    let first = desktop(dir.path(), &bin, false)
        .env("ZERON_EDGE_TOKEN", token)
        .args(["daemon", "install"])
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );

    let plist = dir
        .path()
        .join("Library/LaunchAgents/com.hsmii.companyos.desktop.plist");
    // Simulate a definition created by an older build with permissive mode.
    std::fs::set_permissions(&plist, std::fs::Permissions::from_mode(0o644)).unwrap();

    let second = desktop(dir.path(), &bin, true)
        .env("ZERON_EDGE_TOKEN", token)
        .args(["daemon", "install", "--if-changed"])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );

    let commands = std::fs::read_to_string(dir.path().join("launchctl.log")).unwrap();
    assert_eq!(
        commands
            .lines()
            .filter(|line| line.starts_with("bootstrap "))
            .count(),
        1
    );
    assert!(std::fs::read_to_string(&plist).unwrap().contains(token));
    assert_eq!(
        std::fs::metadata(plist).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn daemon_status_fails_when_launchd_has_no_running_job() {
    let dir = tempfile::tempdir().unwrap();
    let bin = fake_launchctl(dir.path());
    let output = desktop(dir.path(), &bin, false)
        .args(["daemon", "status"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("not loaded"));
}
