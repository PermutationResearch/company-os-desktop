#!/usr/bin/env bash
# Contract §3.4 / §15 success-card: exactly six lines on stdout, --json mirrors
# the same fields, enrolled vs local variants, server attached vs not found,
# and a --token on argv warns while --token-stdin wins.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

setup_sandbox
as_linux
build_release 0.3.0

case_begin "local install: 6 lines, not enrolled, server one-liner printed and never run"
run_installer
assert_rc 0
[[ "$(wc -l <"$OUT" | tr -d ' ')" == "6" ]] || fail "expected 6 card lines, got $(wc -l <"$OUT"): $(cat "$OUT")"
assert_file_contains "$OUT" "✓ Company OS Desktop 0.3.0 installed   channel stable · signed ok (key $DEV_KEY_ID)"
assert_file_contains "$OUT" "  App      ~/.company-os-desktop/app/current"
assert_file_contains "$OUT" "CLI  zeron  (company-os-desktop)"
assert_file_contains "$OUT" "  Daemon   running"
assert_file_contains "$OUT" "logs $DATA_DIR/daemon.log"
assert_file_contains "$OUT" "  Company  local-personal · not enrolled"
assert_file_contains "$OUT" "  Server   not found → curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash"
assert_file_contains "$OUT" "  Next     zeron    ·    zeron doctor"
assert_file_lacks "$FAKEBIN_LOG" "raw.githubusercontent.com"
pass

case_begin "--json mirrors the card fields on one line"
run_installer --json
assert_rc 0
[[ "$(wc -l <"$OUT" | tr -d ' ')" == "1" ]] || fail "--json stdout is not exactly one line"
python3 - "$OUT" "$DEV_KEY_ID" "$DATA_DIR" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
assert doc["ok"] is True, doc
card = doc["card"]
assert card["version"] == "0.3.0" and card["channel"] == "stable" and card["key_id"] == sys.argv[2], card
assert card["cli"] == "zeron" and card["app"] == "~/.company-os-desktop/app/current", card
assert card["daemon"]["state"] == "running" and card["daemon"]["log"] == sys.argv[3] + "/daemon.log", card
assert card["company"] == "local-personal · not enrolled", card
assert card["server"] == {"state": "not_found", "api_base": "http://127.0.0.1:3847"}, card
assert isinstance(card["elapsed_s"], int), card
PY
pass

case_begin "--json failure shape"
FAKE_BIN_DAEMON_EXIT=1 run_installer --json --reinstall
assert_rc 16
[[ "$(cat "$OUT")" == '{"ok":false,"step":8,"code":16,"repair":"zeron daemon install"}' ]] || fail "unexpected json: $(cat "$OUT")"
assert_repair_line
pass

case_begin "enrolled variant: Managed by <company> · device <short id>, server attached"
teardown_sandbox; setup_sandbox; as_macos
build_release 0.3.0
printf 'bundle\n' >"$SANDBOX/cred"; chmod 0600 "$SANDBOX/cred"
FAKE_HEALTH_CODE=200 run_installer --org 11111111-2222-3333-4444-555555555555 --credential-file "$SANDBOX/cred"
assert_rc 0
[[ "$(wc -l <"$OUT" | tr -d ' ')" == "6" ]] || fail "expected 6 card lines"
assert_file_contains "$OUT" "  Company  Managed by Acme · device 3f9a…c1"
assert_file_contains "$OUT" "  Server   attached http://127.0.0.1:3847"
assert_file_contains "$OUT" "  App      ~/Applications/Company OS.app"
assert_file_contains "$OUT" "  Daemon   running  com.hsmii.companyos.desktop"
assert_file_contains "$OUT" '  Next     open -a "Company OS"    ·    zeron doctor'
assert_spy_has "enroll --org 11111111-2222-3333-4444-555555555555 --credential-file $SANDBOX/cred --api-base http://127.0.0.1:3847"
assert_spy_has "daemon restart"
pass

case_begin "--org on a device enrolled with another company -> 22"
run_installer --org 99999999-2222-3333-4444-555555555555 --credential-file "$SANDBOX/cred"
assert_rc 22
assert_file_contains "$ERR" "repair: zeron unenroll"
pass

case_begin "enrollment failure -> 17 and the install is kept"
teardown_sandbox; setup_sandbox; as_linux
build_release 0.3.0
FAKE_BIN_ENROLL_EXIT=17 run_installer --org 11111111-2222-3333-4444-555555555555 --credential-file /dev/null
assert_rc 17
assert_file_contains "$ERR" "repair: zeron enroll --org 11111111-2222-3333-4444-555555555555 --credential-file <path>"
assert_exists "$DATA_DIR/app/current/company-os-desktop"
assert_exists "$DATA_DIR/install.json"
pass

case_begin "token_on_argv_warns_and_stdin_wins"
reset_logs
run_installer --org 11111111-2222-3333-4444-555555555555 --token cosd1.secret --token-stdin
assert_rc 0
assert_file_contains "$ERR" "warning: --token is visible in shell history and ps; prefer --token-stdin"
assert_spy_has "enroll --org 11111111-2222-3333-4444-555555555555 --token-stdin"
assert_spy_lacks "cosd1.secret"
pass

case_begin "--org without a credential source -> 2"
run_installer --org 11111111-2222-3333-4444-555555555555
assert_rc 2
assert_file_contains "$ERR" "repair: sh install.sh --help"
pass

finish
