#!/usr/bin/env bash
# Shared harness for install/tests/*.test.sh.
#
# Every test runs the real install/install.sh under a POSIX shell (dash when
# available) inside a throwaway $HOME with install/tests/fakebin first on PATH,
# so curl, tar, openssl, codesign, spctl, launchctl, systemctl, security,
# docker and uname are fakes: no network, no real daemon, no Keychain. The
# release fixtures are REAL: tarballs carrying a fake company-os-desktop, a v2
# manifest and a release log signed by scripts/sign-release.sh with the
# development key, so the shell verifier is exercised end to end.
set -euo pipefail

TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$TESTS_DIR/../.." && pwd)"
INSTALLER="$ROOT/install/install.sh"
UNINSTALLER="$ROOT/install/uninstall.sh"
SIGN_RELEASE="$ROOT/scripts/sign-release.sh"
FAKE_BIN_SRC="$TESTS_DIR/fixtures/fake-company-os-desktop"
TEST_SH="${TEST_SH:-$(command -v dash || echo sh)}"
DEV_KEY_ID="789aeac8"
export OPENSSL="${OPENSSL:-$(command -v /opt/homebrew/opt/openssl@3/bin/openssl || command -v openssl3 || command -v openssl)}"
RELEASE_KEY="${COMPANY_OS_TEST_RELEASE_KEY:-}"

PASSED=0
FAILED=0
CURRENT_CASE=""

fail() {
  echo "FAIL[${CURRENT_CASE}]: $*" >&2
  [[ -n "${ERR:-}" && -f "${ERR:-}" ]] && { echo "--- installer stderr ---" >&2; tail -n 30 "$ERR" >&2; }
  exit 1
}
pass() { PASSED=$((PASSED + 1)); echo "ok - $CURRENT_CASE"; }
case_begin() { CURRENT_CASE="$1"; }

# Skip the whole file when the development signing key or an Ed25519-capable
# OpenSSL is absent. Skips are loud so a CI runner without the key never
# reads as a pass.
require_signing_key() {
  if [[ -z "$RELEASE_KEY" || ! -r "$RELEASE_KEY" ]]; then
    echo "SKIP: $(basename "${BASH_SOURCE[1]}") needs COMPANY_OS_TEST_RELEASE_KEY=<path to the dev Ed25519 private key>" >&2
    exit 0
  fi
  if ! "$OPENSSL" pkeyutl -help 2>&1 | grep -q -- '-rawin'; then
    echo "SKIP: $(basename "${BASH_SOURCE[1]}") needs an OpenSSL >= 1.1.1 with Ed25519 -rawin (set OPENSSL=…)" >&2
    exit 0
  fi
}

# --- sandbox ---------------------------------------------------------------
SANDBOX=""
setup_sandbox() {
  SANDBOX="$(mktemp -d "${TMPDIR:-/tmp}/cos-install-test.XXXXXX")"
  export HOME="$SANDBOX/home"
  mkdir -p "$HOME/.local/bin"
  export COMPANY_OS_DESKTOP_DATA_DIR="$HOME/.company-os-desktop"
  export COMPANY_OS_DESKTOP_BASE_URL="https://edge.test"
  export COMPANY_OS_DESKTOP_TEAM_ID="TESTTEAM01"
  # A second sandbox in the same process must not capture a PATH that already
  # starts with fakebin, or the delegating fakes would recurse forever.
  export FAKEBIN_REAL_PATH="${FAKEBIN_REAL_PATH:-$PATH}"
  export PATH="$TESTS_DIR/fakebin:$FAKEBIN_REAL_PATH"
  export FAKEBIN_LOG="$SANDBOX/fakebin.log"
  export FAKE_BIN_SPY="$SANDBOX/bin.spy"
  export FAKE_ORDER_LOG="$SANDBOX/order.log"
  export FAKE_CURL_ROOT="$SANDBOX/edge"
  export FAKE_OPENSSL_REAL="$OPENSSL"
  export XDG_CONFIG_HOME="$HOME/.config"
  unset FAKE_CURL_EXIT FAKE_OPENSSL_MODE FAKE_CODESIGN_TEAM_ID FAKE_CODESIGN_VERIFY_EXIT FAKE_SPCTL_EXIT \
    FAKE_BIN_KEY_ID FAKE_BIN_VERIFY_EXIT FAKE_BIN_DAEMON_EXIT FAKE_BIN_ENROLL_EXIT FAKE_HEALTH_CODE \
    ZERON_DATA_DIR COMPANY_OS_DESKTOP_CHANNEL 2>/dev/null || true
  mkdir -p "$FAKE_CURL_ROOT/releases"
  : >"$FAKEBIN_LOG"
  : >"$FAKE_BIN_SPY"
  : >"$FAKE_ORDER_LOG"
  OUT="$SANDBOX/out"
  ERR="$SANDBOX/err"
  DATA_DIR="$COMPANY_OS_DESKTOP_DATA_DIR"
}
teardown_sandbox() {
  [[ -n "$SANDBOX" && -d "$SANDBOX" && "${KEEP_SANDBOX:-0}" != "1" ]] && rm -rf "$SANDBOX"
  return 0
}
reset_logs() { : >"$FAKEBIN_LOG"; : >"$FAKE_BIN_SPY"; : >"$FAKE_ORDER_LOG"; }
# assert_ran_before <fake-invocation-prefix> <binary-args-prefix>: proves the
# gate ran before the downloaded binary (one append-only log for both).
assert_ran_before() {
  local a b
  a="$(grep -n -F -- "$1" "$FAKE_ORDER_LOG" | head -n 1 | cut -d: -f1)"
  b="$(grep -n -F -- "company-os-desktop $2" "$FAKE_ORDER_LOG" | head -n 1 | cut -d: -f1)"
  [[ -n "$a" && -n "$b" && "$a" -lt "$b" ]] || fail "'$1' (line ${a:-none}) did not run before 'company-os-desktop $2' (line ${b:-none})"
}

as_linux() { export FAKE_UNAME_S=Linux FAKE_UNAME_M=x86_64; }
as_macos() { export FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64; }

# --- release fixtures --------------------------------------------------------
# build_release <version> [channel] [sign-release flags…]: tarballs for
# linux-x86_64 and macos-arm64 with the fake binary, then a signed manifest +
# release-log line appended to $FAKE_CURL_ROOT/releases.
build_release() {
  local version="$1" channel="${2:-stable}"
  shift; [[ $# -gt 0 ]] && shift
  local dist="$SANDBOX/dist/$version"
  rm -rf "$dist"; mkdir -p "$dist"
  local linux_dir="$dist/company-os-desktop-$version-linux-x86_64"
  mkdir -p "$linux_dir"
  cp "$FAKE_BIN_SRC" "$linux_dir/company-os-desktop"
  cp "$ROOT/install/linux/company-os-desktop.desktop" "$linux_dir/company-os-desktop.desktop"
  printf 'rtk placeholder\n' >"$linux_dir/rtk"
  (cd "$dist" && PATH="$FAKEBIN_REAL_PATH" tar -czf "$linux_dir.tar.gz" "$(basename "$linux_dir")")
  rm -rf "$linux_dir"
  local app="$dist/Company OS.app"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  cp "$FAKE_BIN_SRC" "$app/Contents/MacOS/company-os-desktop"
  printf '<plist version="1.0"><dict><key>CFBundleVersion</key><string>%s</string></dict></plist>\n' "$version" >"$app/Contents/Info.plist"
  (cd "$dist" && PATH="$FAKEBIN_REAL_PATH" tar -czf "$dist/company-os-desktop-$version-macos-arm64-app.tar.gz" "Company OS.app")
  rm -rf "$app"
  local existing=""
  [[ -s "$FAKE_CURL_ROOT/releases/release-log.jsonl" ]] && existing="$FAKE_CURL_ROOT/releases/release-log.jsonl"
  COMPANY_OS_RELEASE_SIGNING_KEY="$RELEASE_KEY" PATH="$FAKEBIN_REAL_PATH" \
    bash "$SIGN_RELEASE" "$channel" "$version" --dist "$dist" --out "$FAKE_CURL_ROOT/releases" \
      ${existing:+--release-log "$existing"} "$@" >"$SANDBOX/sign.log" 2>&1 \
    || { cat "$SANDBOX/sign.log" >&2; fail "sign-release failed for $version"; }
  cp "$dist"/*.tar.gz "$FAKE_CURL_ROOT/releases/"
}

# --- running the installer ---------------------------------------------------
RC=0
run_installer() {
  set +e
  "$TEST_SH" "$INSTALLER" "$@" >"$OUT" 2>"$ERR" </dev/null
  RC=$?
  set -e
}
run_uninstaller() {
  set +e
  "$TEST_SH" "$UNINSTALLER" "$@" >"$OUT" 2>"$ERR" </dev/null
  RC=$?
  set -e
}

# --- assertions --------------------------------------------------------------
assert_rc() { [[ "$RC" -eq "$1" ]] || fail "expected exit $1, got $RC"; }
assert_repair_line() {
  grep -q '^repair: ' "$ERR" || fail "no 'repair:' line on stderr"
  [[ "$(tail -n 1 "$ERR")" == repair:* ]] || fail "the last stderr line is not the repair line: $(tail -n 1 "$ERR")"
}
assert_file_contains() { grep -Fq -- "$2" "$1" || fail "expected '$2' in ${1#$SANDBOX/}"; }
assert_file_lacks() { ! grep -Fq -- "$2" "$1" || fail "unexpected '$2' in ${1#$SANDBOX/}"; }
assert_exists() { [[ -e "$1" || -L "$1" ]] || fail "expected to exist: ${1#$SANDBOX/}"; }
assert_missing() { [[ ! -e "$1" && ! -L "$1" ]] || fail "expected absent: ${1#$SANDBOX/}"; }
assert_spy_has() { grep -Fq -- "$1" "$FAKE_BIN_SPY" || fail "binary was never invoked with '$1' (spy: $(tr '\n' ';' <"$FAKE_BIN_SPY"))"; }
assert_spy_lacks() { ! grep -Fq -- "$1" "$FAKE_BIN_SPY" || fail "binary was invoked with '$1' (spy: $(tr '\n' ';' <"$FAKE_BIN_SPY"))"; }
assert_spy_empty() { [[ ! -s "$FAKE_BIN_SPY" ]] || fail "the downloaded binary ran: $(tr '\n' ';' <"$FAKE_BIN_SPY")"; }
assert_step_reached() { grep -Fq -- "[$1/9]" "$ERR" || fail "step [$1/9] never printed"; }
assert_step_not_reached() { ! grep -Fq -- "[$1/9]" "$ERR" || fail "step [$1/9] printed but should not have been"; }

# Flip one byte in the middle of a file (tamper helper).
tamper() {
  local file="$1" size
  size="$(wc -c <"$file" | tr -d ' ')"
  python3 - "$file" "$((size / 2))" <<'PY'
import sys
path, off = sys.argv[1], int(sys.argv[2])
data = bytearray(open(path, "rb").read())
data[off] ^= 0x01
open(path, "wb").write(data)
PY
}

finish() {
  teardown_sandbox
  echo "$(basename "${BASH_SOURCE[1]}"): $PASSED passed"
}
