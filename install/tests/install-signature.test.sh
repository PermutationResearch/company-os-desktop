#!/usr/bin/env bash
# Contract §15 install-signature: every trust failure exits with the right
# code, nothing from the download runs before the gate, and nothing stays
# staged. Fixtures are signed for real with the development key; the fakes
# only stand in for the network, the service managers and Apple's tools.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

setup_sandbox
as_linux
build_release 0.3.0

case_begin "tampered manifest.json.sig -> 13, nothing staged, binary never ran"
cp "$FAKE_CURL_ROOT/releases/stable/manifest.json.sig" "$SANDBOX/good.sig"
printf 'AAAA%s\n' "$(cut -c5- "$SANDBOX/good.sig")" >"$FAKE_CURL_ROOT/releases/stable/manifest.json.sig"
run_installer
assert_rc 13
assert_file_contains "$ERR" "manifest signature does not verify under key $DEV_KEY_ID"
assert_repair_line
assert_step_not_reached 4
assert_spy_empty
assert_missing "$DATA_DIR/app"
assert_missing "$DATA_DIR/install.json"
[[ -z "$(ls -d "$DATA_DIR"/.stage.* 2>/dev/null)" ]] || fail "staging dir left behind"
cp "$SANDBOX/good.sig" "$FAKE_CURL_ROOT/releases/stable/manifest.json.sig"
pass

case_begin "tampered manifest bytes -> 13 (signature covers the exact bytes)"
cp "$FAKE_CURL_ROOT/releases/stable/manifest.json" "$SANDBOX/good.json"
sed 's/"version":"0.3.0"/"version":"0.3.9"/' "$SANDBOX/good.json" >"$FAKE_CURL_ROOT/releases/stable/manifest.json"
run_installer
assert_rc 13
assert_repair_line
assert_spy_empty
cp "$SANDBOX/good.json" "$FAKE_CURL_ROOT/releases/stable/manifest.json"
pass

case_begin "tampered tarball -> 12, .partial removed, binary never ran"
cp "$FAKE_CURL_ROOT/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz" "$SANDBOX/good.tar.gz"
tamper "$FAKE_CURL_ROOT/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz"
run_installer
assert_rc 12
assert_file_contains "$ERR" "sha256 mismatch"
assert_file_contains "$ERR" "repair: re-run (partial removed)"
assert_repair_line
[[ -z "$(find "$DATA_DIR" "$HOME" -name '*.partial' 2>/dev/null)" ]] || fail ".partial left behind"
assert_spy_empty
assert_step_not_reached 5
cp "$SANDBOX/good.tar.gz" "$FAKE_CURL_ROOT/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz"
pass

case_begin "truncated download (size mismatch) -> 12"
head -c 100 "$SANDBOX/good.tar.gz" >"$FAKE_CURL_ROOT/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz"
run_installer
assert_rc 12
assert_file_contains "$ERR" "size 100 != manifest"
assert_spy_empty
cp "$SANDBOX/good.tar.gz" "$FAKE_CURL_ROOT/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz"
pass

case_begin "Linux without a usable openssl -> 13 with the apt repair line"
FAKE_OPENSSL_MODE=missing run_installer
assert_rc 13
assert_file_contains "$ERR" "repair: sudo apt-get install -y openssl   # OpenSSL >= 1.1.1 is required to verify releases"
assert_step_not_reached 4
FAKE_OPENSSL_MODE=libressl run_installer
assert_rc 13
assert_file_contains "$ERR" "repair: sudo apt-get install -y openssl"
assert_spy_empty
pass

case_begin "manifest past expires_at -> 13"
build_release 0.3.0 stable --expires-at 2020-01-01T00:00:00Z --published-at 2019-12-01T00:00:00Z
run_installer
assert_rc 13
assert_file_contains "$ERR" "manifest expired at 2020-01-01T00:00:00Z"
assert_repair_line
assert_spy_empty
pass

case_begin "manifest version absent from the release log -> 13"
teardown_sandbox; setup_sandbox; as_linux
build_release 0.3.0
cp "$FAKE_CURL_ROOT/releases/release-log.jsonl" "$SANDBOX/log-0.3.0"
build_release 0.3.1
cp "$SANDBOX/log-0.3.0" "$FAKE_CURL_ROOT/releases/release-log.jsonl"
run_installer
assert_rc 13
assert_file_contains "$ERR" "version 0.3.1 is not in the release log"
assert_spy_empty
pass

case_begin "spliced release-log line (broken prev chain) -> 13"
# A clean two-line log, then the second line's prev is corrupted.
teardown_sandbox; setup_sandbox; as_linux
build_release 0.3.0
build_release 0.3.1
python3 - "$FAKE_CURL_ROOT/releases/release-log.jsonl" <<'PY'
import sys, re
p = sys.argv[1]
lines = open(p).read().splitlines()
lines[1] = re.sub(r'"prev":"[0-9a-f]{64}"', '"prev":"' + "0" * 64 + '"', lines[1])
open(p, "w").write("\n".join(lines) + "\n")
PY
run_installer
assert_rc 13
assert_file_contains "$ERR" "release log chain does not verify"
assert_spy_empty
pass

case_begin "release log served without the last verified head -> 13 (refuses_rollback)"
teardown_sandbox; setup_sandbox; as_linux
build_release 0.3.0
cp "$FAKE_CURL_ROOT/releases/release-log.jsonl" "$SANDBOX/log-0.3.0"
build_release 0.3.1
run_installer
assert_rc 0
head_after="$(cat "$DATA_DIR/updates/seen-log-head")"
# The edge is rolled back to the pre-0.3.1 world: old log, old manifest.
cp "$SANDBOX/log-0.3.0" "$FAKE_CURL_ROOT/releases/release-log.jsonl"
reset_logs
run_installer --version 0.3.0
assert_rc 13
assert_file_contains "$ERR" "release older than the last verified release; refusing rollback"
assert_repair_line
assert_spy_empty
[[ "$(cat "$DATA_DIR/updates/seen-log-head")" == "$head_after" ]] || fail "seen-log-head moved on a refused install"
assert_file_contains "$DATA_DIR/install.json" '"version":"0.3.1"'
pass

case_begin "installer key != compiled key -> 20 and the staged dir is removed"
teardown_sandbox; setup_sandbox; as_linux
build_release 0.3.0
FAKE_BIN_KEY_ID=deadbeef run_installer
assert_rc 20
assert_file_contains "$ERR" "installer key $DEV_KEY_ID != compiled key 'deadbeef'"
assert_file_contains "$ERR" "repair: re-download install.sh from the release page"
assert_repair_line
assert_missing "$DATA_DIR/app/0.3.0"
assert_missing "$DATA_DIR/app/current"
assert_missing "$HOME/.local/bin/zeron"
[[ -z "$(ls -d "$DATA_DIR"/.stage.* 2>/dev/null)" ]] || fail "staging dir left behind"
assert_spy_has "doctor --json"
assert_spy_lacks "daemon install"
pass

case_begin "verify-release refusal from the binary -> 13"
reset_logs
FAKE_BIN_VERIFY_EXIT=13 run_installer
assert_rc 13
assert_file_contains "$ERR" "verify-release refused the manifest"
assert_spy_lacks "daemon install"
assert_missing "$DATA_DIR/app/current"
pass

case_begin "macOS: bundle signed by another Team ID -> 13, binary never ran"
teardown_sandbox; setup_sandbox; as_macos
build_release 0.3.0
FAKE_CODESIGN_TEAM_ID=EVILTEAM99 run_installer
assert_rc 13
assert_file_contains "$ERR" "Team ID 'EVILTEAM99' is not the pinned Team ID"
assert_file_contains "$ERR" "repair: download the notarized dmg from the release page"
assert_repair_line
assert_spy_empty
assert_missing "$HOME/Applications/Company OS.app"
pass

case_begin "macOS: codesign --verify failure and spctl failure -> 13, binary never ran"
FAKE_CODESIGN_VERIFY_EXIT=1 run_installer
assert_rc 13
assert_file_contains "$ERR" "codesign verification failed"
assert_spy_empty
FAKE_SPCTL_EXIT=3 run_installer
assert_rc 13
assert_file_contains "$ERR" "Gatekeeper assessment failed"
assert_spy_empty
pass

case_begin "macOS: pinned Team ID placeholder fails closed without the test override"
env -u COMPANY_OS_DESKTOP_TEAM_ID "$TEST_SH" "$INSTALLER" >"$OUT" 2>"$ERR" </dev/null && RC=0 || RC=$?
assert_rc 13
assert_file_contains "$ERR" "is not the pinned Team ID"
assert_spy_empty
pass

case_begin "macOS: with the Apple gate green the binary verifies the release itself"
run_installer
assert_rc 0
assert_spy_has "verify-release --manifest"
assert_ran_before "codesign --verify --deep --strict" "verify-release"
assert_ran_before "spctl --assess --type execute" "verify-release"
pass

finish
