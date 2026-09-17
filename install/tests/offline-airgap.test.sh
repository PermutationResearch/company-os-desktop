#!/usr/bin/env bash
# Contract §3.7 / §15 offline-airgap: --from-bundle with curl failing (exit 7)
# installs with identical verification, records channel manual, and leaves
# enrollment pending. Also builds the bundle with install/airgap-bundle.sh.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
require_signing_key

setup_sandbox
as_linux
build_release 0.3.0

case_begin "airgap-bundle.sh packs installer, artifacts, manifest, sig, log, sums and keys"
bundle_tar="$SANDBOX/company-os-desktop-0.3.0-airgap.tar"
PATH="$FAKEBIN_REAL_PATH" bash "$ROOT/install/airgap-bundle.sh" --version 0.3.0 --platform linux-x86_64 --platform macos-arm64 \
  --releases "$FAKE_CURL_ROOT/releases" --out "$bundle_tar" >"$SANDBOX/bundle.log" 2>&1 || { cat "$SANDBOX/bundle.log" >&2; fail "airgap-bundle.sh failed"; }
listing="$(PATH="$FAKEBIN_REAL_PATH" tar -tf "$bundle_tar")"
for want in install.sh uninstall.sh releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz \
  releases/company-os-desktop-0.3.0-macos-arm64-app.tar.gz releases/manifests/0.3.0.json releases/manifests/0.3.0.json.sig \
  releases/stable/manifest.json releases/stable/manifest.json.sig releases/release-log.jsonl releases/SHA256SUMS releases/SHA256SUMS.sig \
  keys/cos-release-dev-2026.pub keys/KEY_IDS sbom.cdx.json; do
  grep -Fq -- "$want" <<<"$listing" || fail "bundle lacks $want: $listing"
done
pass

case_begin "--from-bundle succeeds with curl exiting 7 and never touches the network"
mkdir -p "$SANDBOX/bundle"
(cd "$SANDBOX/bundle" && PATH="$FAKEBIN_REAL_PATH" tar -xf "$bundle_tar")
FAKE_CURL_EXIT=7 run_installer --from-bundle "$SANDBOX/bundle" --org 11111111-2222-3333-4444-555555555555 --credential-file /dev/null
assert_rc 0
# The only curl call is the loopback health probe; nothing was fetched from the edge.
assert_file_lacks "$FAKEBIN_LOG" "https://edge.test"
assert_file_contains "$DATA_DIR/install.json" '"method":"airgap"'
assert_file_contains "$DATA_DIR/install.json" '"channel":"manual"'
assert_file_contains "$DATA_DIR/policy/local.json" '{"update":{"channel":"manual"}}'
assert_spy_has "verify-release --manifest"
assert_spy_lacks "enroll"
assert_missing "$DATA_DIR/enrollment.json"
assert_file_contains "$OUT" "enrollment pending"
assert_file_contains "$OUT" "  Server   not found"
pass

case_begin "doctor reports enrollment: pending after an airgap install"
"$HOME/.local/bin/zeron" doctor >"$SANDBOX/doctor.out"
grep -Fq "enrollment: pending" "$SANDBOX/doctor.out" || fail "doctor did not report pending: $(cat "$SANDBOX/doctor.out")"
pass

case_begin "a tampered bundle is refused exactly like a tampered download"
tamper "$SANDBOX/bundle/releases/company-os-desktop-0.3.0-linux-x86_64.tar.gz"
FAKE_CURL_EXIT=7 run_installer --from-bundle "$SANDBOX/bundle" --reinstall
assert_rc 12
assert_repair_line
pass

case_begin "--from-bundle with a missing directory -> 2"
run_installer --from-bundle "$SANDBOX/nope"
assert_rc 2
assert_repair_line
pass

finish
