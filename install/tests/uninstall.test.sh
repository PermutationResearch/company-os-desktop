#!/usr/bin/env bash
# Contract §3.6 / §15 uninstall: keeps profiles/ and device-id, always removes
# credential/keys/unit/links/enrollment, --purge removes the data dir, the
# queue and the Keychain items (fake security); the fake docker is never run.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

seed_state() {
  mkdir -p "$DATA_DIR/profiles/default" "$DATA_DIR/secrets" "$DATA_DIR/telemetry/queue" "$DATA_DIR/logs"
  printf 'device-0001\n' >"$DATA_DIR/device-id"
  printf 'profile\n' >"$DATA_DIR/profiles/default/state.json"
  printf 'login\n' >"$DATA_DIR/secrets/anthropic"
  printf 'cred\n' >"$DATA_DIR/secrets/device-credential"
  printf 'key\n' >"$DATA_DIR/secrets/device-key"
  printf 'rpc\n' >"$DATA_DIR/rpc-token"
  printf 'q\n' >"$DATA_DIR/telemetry/queue/1.jsonl"
}

run_platform() {
  local platform="$1"
  setup_sandbox
  "as_$platform"
  build_release 0.3.0
  run_installer --org 11111111-2222-3333-4444-555555555555 --credential-file /dev/null
  assert_rc 0
  seed_state
  reset_logs

  case_begin "$platform: uninstall keeps profiles, device-id and provider logins"
  run_uninstaller --yes
  assert_rc 0
  assert_exists "$DATA_DIR/profiles/default/state.json"
  [[ "$(cat "$DATA_DIR/device-id")" == "device-0001" ]] || fail "device-id removed"
  assert_exists "$DATA_DIR/secrets/anthropic"
  assert_missing "$DATA_DIR/secrets/device-credential"
  assert_missing "$DATA_DIR/secrets/device-key"
  assert_missing "$DATA_DIR/enrollment.json"
  assert_missing "$DATA_DIR/rpc-token"
  assert_missing "$DATA_DIR/install.json"
  assert_missing "$DATA_DIR/policy"
  assert_missing "$DATA_DIR/app"
  assert_missing "$HOME/.local/bin/zeron"
  assert_missing "$HOME/.local/bin/company-os-desktop"
  assert_missing "$HOME/.local/share/applications/company-os-desktop.desktop"
  assert_missing "$HOME/Applications/Company OS.app"
  assert_spy_has "unenroll --yes"
  assert_spy_has "daemon uninstall"
  assert_file_contains "$ERR" "install.sh | bash -s -- --uninstall"
  assert_file_lacks "$FAKEBIN_LOG" "docker"
  pass

  case_begin "$platform: --purge removes the data dir, the queue and the Keychain items"
  # Re-install so there is something to purge, then seed again.
  reset_logs
  run_installer
  assert_rc 0
  seed_state
  reset_logs
  run_uninstaller --purge --yes
  assert_rc 0
  assert_missing "$DATA_DIR"
  if [[ "$platform" == macos ]]; then
    assert_file_contains "$FAKEBIN_LOG" "security delete-generic-password -s com.hsmii.companyos.desktop.device-credential"
    assert_file_contains "$FAKEBIN_LOG" "security delete-generic-password -s com.hsmii.companyos.desktop.telemetry-install-id"
  fi
  assert_file_lacks "$FAKEBIN_LOG" "docker"
  pass

  case_begin "$platform: with the binary gone the shell twin still removes the unit and links"
  reset_logs
  run_installer
  assert_rc 0
  rm -rf "$DATA_DIR/app" "$HOME/Applications/Company OS.app"
  reset_logs
  run_uninstaller --yes
  assert_rc 0
  if [[ "$platform" == linux ]]; then
    assert_file_contains "$FAKEBIN_LOG" "systemctl --user disable --now company-os-desktop.service"
    assert_missing "$HOME/.config/systemd/user/company-os-desktop.service"
  else
    assert_file_contains "$FAKEBIN_LOG" "launchctl bootout gui/$(id -u)/com.hsmii.companyos.desktop"
    assert_missing "$HOME/Library/LaunchAgents/com.hsmii.companyos.desktop.plist"
  fi
  assert_missing "$HOME/.local/bin/zeron"
  assert_spy_empty
  pass

  case_begin "$platform: non-interactive without --yes refuses with a repair line"
  run_uninstaller
  assert_rc 2
  assert_file_contains "$ERR" "repair: sh uninstall.sh --yes"
  pass

  case_begin "$platform: install.sh --uninstall delegates to uninstall.sh"
  run_installer
  assert_rc 0
  run_installer --uninstall --purge
  assert_rc 0
  assert_missing "$DATA_DIR"
  pass

  teardown_sandbox
}

run_platform linux
run_platform macos
finish
