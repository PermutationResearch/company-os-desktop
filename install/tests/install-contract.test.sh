#!/usr/bin/env bash
# Behavioural half of the installer contract (§3.3 exit-code table, §4.5
# producer): the static text checks live in scripts/install-contract.test.sh
# and run first; then each preflight/network exit code is provoked for real
# and the signing producer's output is verified independently with openssl.
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

case_begin "static contract (scripts/install-contract.test.sh)"
bash "$ROOT/scripts/install-contract.test.sh" >"${TMPDIR:-/tmp}/install-contract.static.log" 2>&1 \
  || { cat "${TMPDIR:-/tmp}/install-contract.static.log" >&2; fail "static contract failed"; }
bash "$ROOT/scripts/installer-sync-contract.test.sh" >/dev/null
pass

setup_sandbox
as_linux

case_begin "--help exits 0 and documents every flag"
run_installer --help
assert_rc 0
for flag in --org --credential-file --token-stdin --token-file --token --api-base --channel --version --from-bundle \
  --no-daemon --no-enroll --replace-zeron --reinstall --dry-run --json --uninstall --purge; do
  assert_file_contains "$OUT" "$flag"
done
pass

case_begin "usage errors exit 2 with the help repair line"
run_installer --bogus
assert_rc 2; assert_file_contains "$ERR" "repair: sh install.sh --help"; assert_repair_line
run_installer --channel nightly
assert_rc 2; assert_repair_line
run_installer --version
assert_rc 2; assert_repair_line
run_installer --json --bogus
assert_rc 2
[[ "$(cat "$OUT")" == '{"ok":false,"step":0,"code":2,"repair":"sh install.sh --help"}' ]] || fail "json usage error: $(cat "$OUT")"
pass

case_begin "Windows (MSYS/MINGW/CYGWIN) exits 19"
for s in MSYS_NT-10.0 MINGW64_NT-10.0 CYGWIN_NT-10.0; do
  FAKE_UNAME_S="$s" run_installer
  assert_rc 19
  assert_file_contains "$ERR" "repair: see docs/device-plane/WINDOWS.md"
done
pass

case_begin "unsupported platform / architecture exits 10"
FAKE_UNAME_S=FreeBSD run_installer
assert_rc 10; assert_file_contains "$ERR" "repair: see docs/device-plane/INSTALL.md#platforms"
FAKE_UNAME_S=Linux FAKE_UNAME_M=riscv64 run_installer
assert_rc 10; assert_repair_line
FAKE_UNAME_S=Darwin FAKE_UNAME_M=ppc run_installer
assert_rc 10; assert_repair_line
pass

case_begin "insufficient disk exits 14"
FAKE_DF_AVAIL_KIB=1000 run_installer
assert_rc 14
assert_file_contains "$ERR" "repair: zeron doctor --fix"
assert_step_not_reached 2
pass

case_begin "busy install lock exits 21; a stale lock is reclaimed"
mkdir -p "$DATA_DIR"
printf '%s\n' "$$" >"$DATA_DIR/install.lock"      # this test process is alive
run_installer
assert_rc 21
assert_file_contains "$ERR" "repair: wait; or rm ~/.company-os-desktop/install.lock if no installer runs"
printf '999999999\n' >"$DATA_DIR/install.lock"    # dead pid
run_installer
[[ "$RC" -ne 21 ]] || fail "stale lock was not reclaimed"
assert_missing "$DATA_DIR/install.lock"
pass

case_begin "network failure exits 11 with the airgap hint"
run_installer                                      # nothing under FAKE_CURL_ROOT/releases yet
assert_rc 11
assert_file_contains "$ERR" "repair: re-run; or use --from-bundle <dir>"
FAKE_CURL_EXIT=6 run_installer
assert_rc 11
pass

case_begin "data dir that cannot be created exits 15"
# The installer self-heals a 0500 dir it owns (chmod 0700), so provoke a real
# failure: something that is not a directory sits at the data dir path.
rm -rf "$DATA_DIR"; : >"$DATA_DIR"
run_installer
rm -f "$DATA_DIR"
assert_rc 15
assert_file_contains "$ERR" "repair: chmod 0700 ~/.company-os-desktop"
pass

require_signing_key
case_begin "sign-release.sh output verifies with openssl and chains"
build_release 0.3.0
build_release 0.3.1 beta
rel="$FAKE_CURL_ROOT/releases"
pem="$SANDBOX/dev.pem"
printf -- '-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA0B9N6uSsAwD1C+I/I09ESmdSa1iLlcUEV76pnS4ZFls=\n-----END PUBLIC KEY-----\n' >"$pem"
verify() { "$OPENSSL" base64 -d -A -in "$2" -out "$SANDBOX/sig.bin" && "$OPENSSL" pkeyutl -verify -pubin -inkey "$pem" -rawin -in "$1" -sigfile "$SANDBOX/sig.bin" >/dev/null 2>&1; }
verify "$rel/stable/manifest.json" "$rel/stable/manifest.json.sig" || fail "stable manifest signature"
verify "$rel/beta/manifest.json" "$rel/beta/manifest.json.sig" || fail "beta manifest signature"
verify "$rel/manifests/0.3.0.json" "$rel/manifests/0.3.0.json.sig" || fail "versioned manifest signature"
verify "$rel/SHA256SUMS" "$rel/SHA256SUMS.sig" || fail "SHA256SUMS signature"
cmp "$rel/stable/manifest.json" "$rel/manifest.json" || fail "root alias differs from stable"
cmp "$rel/stable/manifest.json" "$rel/manifests/0.3.0.json" || fail "versioned manifest differs"
grep -q '"schema":"company-os-desktop.release-manifest.v2"' "$rel/stable/manifest.json" || fail "schema"
grep -q "\"key_id\":\"$DEV_KEY_ID\"" "$rel/stable/manifest.json" || fail "key_id"
grep -q '"channel":"beta"' "$rel/beta/manifest.json" || fail "beta channel"
python3 - "$rel/stable/manifest.json" "$rel/company-os-desktop-0.3.0-linux-x86_64.tar.gz" <<'PY'
import hashlib, json, os, sys, datetime
m = json.load(open(sys.argv[1]))
f = m["files"][os.path.basename(sys.argv[2])]
assert f["sha256"] == hashlib.sha256(open(sys.argv[2], "rb").read()).hexdigest(), "sha256"
assert f["size"] == os.path.getsize(sys.argv[2]), "size"
p = datetime.datetime.strptime(m["published_at"], "%Y-%m-%dT%H:%M:%SZ")
e = datetime.datetime.strptime(m["expires_at"], "%Y-%m-%dT%H:%M:%SZ")
assert (e - p) <= datetime.timedelta(days=30), "expires_at > published_at + 30d"
PY
[[ "$(wc -l <"$rel/release-log.jsonl" | tr -d ' ')" == "2" ]] || fail "release log should have 2 lines"
python3 - "$rel/release-log.jsonl" <<'PY'
import hashlib, json, sys
lines = open(sys.argv[1]).read().splitlines()
prev = ""
for i, line in enumerate(lines, 1):
    obj = json.loads(line)
    assert obj["seq"] == i, ("seq", obj)
    assert obj["prev"] == prev, ("prev chain", obj)
    assert line.endswith('"}') and ',"sig":"' in line
    body = line[: line.rindex(',"sig":"')] + "}"
    assert json.loads(body)["version"] == obj["version"]
    prev = hashlib.sha256(line.encode()).hexdigest()
PY
line1="$(sed -n 1p "$rel/release-log.jsonl")"
printf '%s' "${line1%,\"sig\":*}}" >"$SANDBOX/body1"
printf '%s' "$(sed -n 's/.*,"sig":"\([^"]*\)"}$/\1/p' <<<"$line1")" >"$SANDBOX/sig1"
verify "$SANDBOX/body1" "$SANDBOX/sig1" || fail "release-log line 1 signature over the body sans sig"
pass

case_begin "sign-release.sh refuses to run without a key or with a non-Ed25519 key"
set +e
(cd "$SANDBOX" && env -u COMPANY_OS_RELEASE_SIGNING_KEY PATH="$FAKEBIN_REAL_PATH" bash "$SIGN_RELEASE" stable 0.3.0 --dist "$SANDBOX/dist/0.3.0" --out "$SANDBOX/x") >/dev/null 2>&1; rc=$?
set -e
[[ "$rc" == "2" ]] || fail "no key should exit 2, got $rc"
"$OPENSSL" genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$SANDBOX/rsa.key" >/dev/null 2>&1
set +e
(cd "$SANDBOX" && COMPANY_OS_RELEASE_SIGNING_KEY="$SANDBOX/rsa.key" PATH="$FAKEBIN_REAL_PATH" bash "$SIGN_RELEASE" stable 0.3.0 --dist "$SANDBOX/dist/0.3.0" --out "$SANDBOX/x") >"$SANDBOX/rsa.log" 2>&1; rc=$?
set -e
[[ "$rc" == "2" ]] || fail "RSA key should exit 2, got $rc: $(cat "$SANDBOX/rsa.log")"
grep -q "key is not Ed25519" "$SANDBOX/rsa.log" || fail "wrong message: $(cat "$SANDBOX/rsa.log")"
pass

finish
