#!/usr/bin/env bash
# Contract §3.5 / §15: a second run of the same version relinks only, leaves
# device-id / enrollment.json / telemetry/ untouched, asks the binary for
# `daemon install --if-changed` instead of a restart, and exits 0 both times.
# Runs the Linux path (openssl verifier) and the macOS path (codesign gate).
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

run_platform() {
  local platform="$1"
  setup_sandbox
  "as_$platform"
  build_release 0.3.0

  case_begin "$platform: first install lays out app, links, install.json"
  run_installer
  assert_rc 0
  for n in 1 2 3 4 5 6 7 8 9; do assert_step_reached "$n"; done
  [[ "$(wc -l <"$OUT" | tr -d ' ')" == "6" ]] || fail "card is not 6 lines: $(cat "$OUT")"
  assert_exists "$HOME/.local/bin/company-os-desktop"
  assert_exists "$HOME/.local/bin/zeron"
  if [[ "$platform" == linux ]]; then
    assert_exists "$DATA_DIR/app/0.3.0/company-os-desktop"
    [[ "$(readlink "$DATA_DIR/app/current")" == "0.3.0" ]] || fail "app/current does not point at 0.3.0"
    assert_exists "$HOME/.local/share/applications/company-os-desktop.desktop"
    assert_file_contains "$HOME/.local/share/applications/company-os-desktop.desktop" "Exec=$HOME/.local/bin/company-os-desktop %U"
    assert_file_contains "$DATA_DIR/install.json" '"install_kind":"managed"'
  else
    assert_exists "$HOME/Applications/Company OS.app/Contents/MacOS/company-os-desktop"
    assert_file_contains "$DATA_DIR/install.json" '"install_kind":"mac_app"'
    assert_file_contains "$FAKEBIN_LOG" "codesign --verify --deep --strict"
    assert_file_contains "$FAKEBIN_LOG" "spctl --assess --type execute"
  fi
  assert_file_contains "$DATA_DIR/install.json" '"schema":"company-os-desktop.install.v1"'
  assert_file_contains "$DATA_DIR/install.json" "\"release_key_id\":\"$DEV_KEY_ID\""
  assert_file_contains "$DATA_DIR/policy/local.json" '{"update":{"channel":"stable"}}'
  assert_exists "$DATA_DIR/updates/seen-log-head"
  assert_file_contains "$DATA_DIR/updates/update-log.jsonl" '"version":"0.3.0"'
  assert_spy_has "verify-release --manifest"
  assert_spy_has "daemon install"
  assert_spy_lacks "daemon install --if-changed"
  assert_missing "$DATA_DIR/install.lock"
  # Nothing the script left behind is a staging or work dir.
  [[ -z "$(ls -d "$DATA_DIR"/.stage.* "$DATA_DIR"/.install-work.* 2>/dev/null)" ]] || fail "staging dirs left behind"
  pass

  case_begin "$platform: second run relinks only and never restarts an unchanged daemon"
  # Per-device state that a re-run must never touch.
  printf 'device-0001\n' >"$DATA_DIR/device-id"
  mkdir -p "$DATA_DIR/telemetry/queue" "$DATA_DIR/profiles/default" "$DATA_DIR/secrets" "$DATA_DIR/adapters"
  printf '{"schema":"company_os.device_enrollment.v1","company_id":"c1","company_display_name":"Acme","device_id":"3f9a1b2c3d4e5f60a1b2c3d4e5f6a7c1"}\n' >"$DATA_DIR/enrollment.json"
  printf 'queued\n' >"$DATA_DIR/telemetry/queue/1.jsonl"
  printf 'login\n' >"$DATA_DIR/secrets/openai"
  printf '{"update":{"channel":"stable"},"local":"knob"}\n' >"$DATA_DIR/policy/local.json"
  local before_bin before_head
  before_bin="$(find "$HOME/.local/bin" "$DATA_DIR" -path "$DATA_DIR/updates" -prune -o -type f -print -o -type l -print | sort | xargs ls -l | shasum | cut -d' ' -f1)"
  before_head="$(cat "$DATA_DIR/updates/seen-log-head")"
  reset_logs
  run_installer
  assert_rc 0
  assert_file_contains "$ERR" "already installed — relinking"
  assert_file_contains "$ERR" "[4/9] download  skipped"
  [[ "$(cat "$DATA_DIR/device-id")" == "device-0001" ]] || fail "device-id changed"
  assert_file_contains "$DATA_DIR/enrollment.json" '"company_id":"c1"'
  assert_exists "$DATA_DIR/telemetry/queue/1.jsonl"
  assert_exists "$DATA_DIR/secrets/openai"
  assert_file_contains "$DATA_DIR/policy/local.json" '"local":"knob"'
  [[ "$(cat "$DATA_DIR/updates/seen-log-head")" == "$before_head" ]] || fail "seen-log-head moved on a same-version re-run"
  assert_spy_has "daemon install --if-changed"
  assert_spy_lacks "daemon restart"
  assert_spy_lacks "verify-release"
  assert_file_lacks "$FAKEBIN_LOG" "company-os-desktop-0.3.0-"
  assert_file_contains "$OUT" "Managed by Acme · device 3f9a…c1"
  pass

  case_begin "$platform: newer release stages, flips and reinstalls the daemon"
  build_release 0.3.1
  reset_logs
  run_installer
  assert_rc 0
  assert_file_contains "$DATA_DIR/install.json" '"version":"0.3.1"'
  assert_spy_has "verify-release"
  assert_spy_has "daemon install"
  assert_spy_lacks "--if-changed"
  [[ "$(cat "$DATA_DIR/updates/seen-log-head")" != "$before_head" ]] || fail "seen-log-head did not advance"
  if [[ "$platform" == linux ]]; then
    [[ "$(readlink "$DATA_DIR/app/current")" == "0.3.1" ]] || fail "app/current not flipped"
    assert_exists "$DATA_DIR/app/0.3.0/company-os-desktop"
  fi
  assert_file_contains "$DATA_DIR/policy/local.json" '"local":"knob"'
  pass

  case_begin "$platform: the channel offering an older version is refused as rollback"
  # The edge now serves 0.3.0 again on the stable alias (still a valid, logged manifest).
  cp "$FAKE_CURL_ROOT/releases/manifests/0.3.0.json" "$FAKE_CURL_ROOT/releases/stable/manifest.json"
  cp "$FAKE_CURL_ROOT/releases/manifests/0.3.0.json.sig" "$FAKE_CURL_ROOT/releases/stable/manifest.json.sig"
  reset_logs
  run_installer
  assert_rc 13
  assert_file_contains "$ERR" "release older than the last verified release; refusing rollback"
  assert_repair_line
  assert_file_contains "$DATA_DIR/install.json" '"version":"0.3.1"'
  pass

  case_begin "$platform: explicit --version downgrades"
  reset_logs
  run_installer --version 0.3.0
  assert_rc 0
  assert_file_contains "$DATA_DIR/install.json" '"version":"0.3.0"'
  pass

  case_begin "$platform: --dry-run verifies and changes nothing"
  build_release 0.3.2
  reset_logs
  run_installer --dry-run --json
  assert_rc 0
  assert_file_contains "$OUT" '"dry_run":true'
  assert_file_contains "$OUT" '"version":"0.3.2"'
  assert_file_contains "$DATA_DIR/install.json" '"version":"0.3.0"'
  assert_spy_empty
  pass

  teardown_sandbox
}

run_platform linux
run_platform macos
finish
