#!/usr/bin/env bash
# Fresh-$HOME lifecycle against the REAL binary (contract §15):
#   install → doctor exits 0 → re-run relinks → uninstall keeps profiles → --purge.
#
# The release is built locally: scripts/package-linux.sh (or the macOS app
# tarball on Darwin), signed with the development key by scripts/sign-release.sh,
# and served to the installer as an airgap bundle (file://), so no edge, no
# network and no Apple notarization are needed. On macOS the Team ID gate is
# pointed at the local ad-hoc signature's absence of a Team ID only when
# COMPANY_OS_E2E_TEAM_ID is set; otherwise the macOS run is skipped because
# the gate must fail closed for unsigned bundles.
#
# Usage: COMPANY_OS_TEST_RELEASE_KEY=<dev key> scripts/e2e-install.sh
# Env:   OPENSSL (an OpenSSL >= 1.1.1), PROFILE=debug (default; fast build),
#        ZERON_E2E_KEEP_LOGS=1 to keep the sandbox.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
for required_command in cargo tar jq; do
  if ! command -v "$required_command" >/dev/null 2>&1; then
    echo "FAIL: required command is unavailable: $required_command" >&2
    exit 1
  fi
done
KEY="${COMPANY_OS_TEST_RELEASE_KEY:-}"
[[ -n "$KEY" && -r "$KEY" ]] || { echo "SKIP: COMPANY_OS_TEST_RELEASE_KEY must point at the development Ed25519 private key" >&2; exit 0; }
export OPENSSL="${OPENSSL:-$(command -v /opt/homebrew/opt/openssl@3/bin/openssl || command -v openssl)}"
"$OPENSSL" pkeyutl -help 2>&1 | grep -q -- '-rawin' || { echo "SKIP: $OPENSSL lacks Ed25519 -rawin" >&2; exit 0; }
if [[ "$(uname -s)" == "Darwin" && -z "${COMPANY_OS_E2E_TEAM_ID:-}" ]]; then
  echo "SKIP: on macOS the installer's Team ID gate fails closed for unsigned dev bundles; set COMPANY_OS_E2E_TEAM_ID to the identity's Team ID after CODESIGN_IDENTITY packaging" >&2
  exit 0
fi

TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
[[ -n "$TARGET_DIR" ]] || { echo "FAIL: cargo metadata did not report a target directory" >&2; exit 1; }
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
SANDBOX="$(mktemp -d "${TMPDIR:-/tmp}/cos-e2e-install.XXXXXX")"
STATUS=1
cleanup() {
  if [[ "$STATUS" -ne 0 ]]; then
    echo "--- last installer output ---" >&2; cat "$SANDBOX/last.err" 2>/dev/null >&2 || true
  fi
  if [[ "${ZERON_E2E_KEEP_LOGS:-0}" != "1" ]]; then rm -rf "$SANDBOX"; else echo "sandbox kept in $SANDBOX"; fi
}
trap cleanup EXIT

# 1. Build + package + sign into an airgap-style release tree.
echo "[e2e-install] packaging $VERSION"
(cd "$ROOT" && PROFILE="${PROFILE:-debug}" scripts/package-linux.sh >"$SANDBOX/package.log" 2>&1) \
  || { cat "$SANDBOX/package.log" >&2; echo "FAIL: package-linux.sh" >&2; exit 1; }
DIST="$SANDBOX/dist"; mkdir -p "$DIST"
cp "$ROOT"/target/package/company-os-desktop-"$VERSION"-linux-*.tar.gz "$DIST/"
COMPANY_OS_RELEASE_SIGNING_KEY="$KEY" "$ROOT/scripts/sign-release.sh" stable "$VERSION" \
  --dist "$DIST" --out "$SANDBOX/bundle/releases" >"$SANDBOX/sign.log" 2>&1 \
  || { cat "$SANDBOX/sign.log" >&2; echo "FAIL: sign-release.sh" >&2; exit 1; }
cp "$DIST"/*.tar.gz "$SANDBOX/bundle/releases/"
cp "$ROOT/install/install.sh" "$ROOT/install/uninstall.sh" "$SANDBOX/bundle/"

# 2. Fresh HOME.
export HOME="$SANDBOX/home"; mkdir -p "$HOME"
export COMPANY_OS_DESKTOP_DATA_DIR="$HOME/.company-os-desktop"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
run_step() { # run_step <label> <expected-exit> <cmd…>
  local label="$1" want="$2"; shift 2
  set +e; "$@" >"$SANDBOX/last.out" 2>"$SANDBOX/last.err"; local rc=$?; set -e
  [[ "$rc" -eq "$want" ]] || { echo "FAIL: $label exited $rc, want $want" >&2; exit 1; }
  echo "[e2e-install] $label: ok (exit $rc)"
}

run_step "install --from-bundle" 0 sh "$SANDBOX/bundle/install.sh" --from-bundle "$SANDBOX/bundle"
[[ "$(wc -l <"$SANDBOX/last.out" | tr -d ' ')" == "6" ]] || { echo "FAIL: card is not 6 lines"; cat "$SANDBOX/last.out"; exit 1; }
BIN="$HOME/.local/bin/company-os-desktop"
[[ -x "$BIN" && -L "$HOME/.local/bin/zeron" ]] || { echo "FAIL: CLI links missing" >&2; exit 1; }
run_step "doctor --json" 0 "$BIN" doctor --json
grep -q '"id":"install"' "$SANDBOX/last.out" || { echo "FAIL: doctor lacks the install check" >&2; exit 1; }
run_step "re-run relinks" 0 sh "$SANDBOX/bundle/install.sh" --from-bundle "$SANDBOX/bundle"
grep -q "already installed — relinking" "$SANDBOX/last.err" || { echo "FAIL: second run did not relink" >&2; exit 1; }
mkdir -p "$COMPANY_OS_DESKTOP_DATA_DIR/profiles/default"; printf 'p\n' >"$COMPANY_OS_DESKTOP_DATA_DIR/profiles/default/marker"
run_step "uninstall" 0 sh "$SANDBOX/bundle/uninstall.sh" --yes
[[ -f "$COMPANY_OS_DESKTOP_DATA_DIR/profiles/default/marker" ]] || { echo "FAIL: uninstall removed profiles/" >&2; exit 1; }
[[ ! -e "$COMPANY_OS_DESKTOP_DATA_DIR/app" && ! -L "$HOME/.local/bin/zeron" ]] || { echo "FAIL: uninstall left app/ or links" >&2; exit 1; }
run_step "reinstall for purge" 0 sh "$SANDBOX/bundle/install.sh" --from-bundle "$SANDBOX/bundle" --no-daemon
run_step "uninstall --purge" 0 sh "$SANDBOX/bundle/uninstall.sh" --yes --purge
[[ ! -e "$COMPANY_OS_DESKTOP_DATA_DIR" ]] || { echo "FAIL: --purge left the data dir" >&2; exit 1; }
STATUS=0
echo "e2e-install passed"
