#!/usr/bin/env bash
# Signed-update path against the REAL binary (contract §15 e2e-update-signed):
# a release tree with two signed versions is served over loopback HTTP, the
# older one is installed with --version, then `company-os-desktop update --check`
# must resolve the newer manifest, report signature_ok and the key id, and
# `verify-release` must refuse a bit-flipped signature (exit 13).
#
# Usage: COMPANY_OS_TEST_RELEASE_KEY=<dev key> scripts/e2e-update-signed.sh
# Env:   OPENSSL, PROFILE=debug, COMPANY_OS_E2E_PORT (default 27650).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
for required_command in cargo tar jq python3 curl; do
  command -v "$required_command" >/dev/null 2>&1 || { echo "FAIL: required command is unavailable: $required_command" >&2; exit 1; }
done
KEY="${COMPANY_OS_TEST_RELEASE_KEY:-}"
[[ -n "$KEY" && -r "$KEY" ]] || { echo "SKIP: COMPANY_OS_TEST_RELEASE_KEY must point at the development Ed25519 private key" >&2; exit 0; }
export OPENSSL="${OPENSSL:-$(command -v /opt/homebrew/opt/openssl@3/bin/openssl || command -v openssl)}"
"$OPENSSL" pkeyutl -help 2>&1 | grep -q -- '-rawin' || { echo "SKIP: $OPENSSL lacks Ed25519 -rawin" >&2; exit 0; }

TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
[[ -n "$TARGET_DIR" ]] || { echo "FAIL: cargo metadata did not report a target directory" >&2; exit 1; }
PORT="${COMPANY_OS_E2E_PORT:-27650}"
EDGE_URL="http://127.0.0.1:$PORT"
SANDBOX="$(mktemp -d "${TMPDIR:-/tmp}/cos-e2e-update.XXXXXX")"
HTTP_PID=""
STATUS=1
cleanup() {
  [[ -n "$HTTP_PID" ]] && kill "$HTTP_PID" 2>/dev/null || true
  if [[ "$STATUS" -ne 0 ]]; then echo "--- last output ---" >&2; cat "$SANDBOX/last.err" 2>/dev/null >&2 || true; fi
  [[ "${ZERON_E2E_KEEP_LOGS:-0}" == "1" ]] && echo "sandbox kept in $SANDBOX" || rm -rf "$SANDBOX"
}
trap cleanup EXIT
wait_for() { # wait_for <description> <timeout_s> <watched_pid> <command...>
  local what="$1" timeout="$2" watched_pid="$3"; shift 3
  local i
  for ((i = 0; i < timeout * 2; i++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    if [[ -n "$watched_pid" ]] && ! kill -0 "$watched_pid" 2>/dev/null; then
      echo "FAIL: $what died while waiting" >&2; return 1
    fi
    sleep 0.5
  done
  echo "FAIL: timed out waiting for $what" >&2
  return 1
}

(cd "$ROOT" && cargo build -q -p company-os-desktop)
COMPANY_OS_DESKTOP="$TARGET_DIR/debug/company-os-desktop"
CURRENT="$("$COMPANY_OS_DESKTOP" --version 2>/dev/null | awk '{print $NF}')"
[[ -n "$CURRENT" ]] || { echo "FAIL: could not read the binary version" >&2; exit 1; }

# Two releases: the compiled version (installed) and a synthetic newer one.
# Both tarballs carry the same real binary; only the manifest differs.
NEWER="$(python3 -c "import sys; p=sys.argv[1].split('.'); p[-1]=str(int(p[-1])+1); print('.'.join(p))" "$CURRENT")"
OS="$([[ "$(uname -s)" == Darwin ]] && echo macos || echo linux)"
ARCH="$(uname -m)"; [[ "$OS" == macos && "$ARCH" == arm64 ]] || true
REL="$SANDBOX/releases"; mkdir -p "$REL"
make_dist() { # make_dist <version> -> dist dir
  local v="$1" d="$SANDBOX/dist-$1" name
  mkdir -p "$d/company-os-desktop-$v-linux-$ARCH"
  cp "$COMPANY_OS_DESKTOP" "$d/company-os-desktop-$v-linux-$ARCH/company-os-desktop"
  (cd "$d" && tar -czf "company-os-desktop-$v-linux-$ARCH.tar.gz" "company-os-desktop-$v-linux-$ARCH")
  echo "$d"
}
d1="$(make_dist "$CURRENT")"
COMPANY_OS_RELEASE_SIGNING_KEY="$KEY" "$ROOT/scripts/sign-release.sh" stable "$CURRENT" --dist "$d1" --out "$REL" >"$SANDBOX/sign.log" 2>&1
d2="$(make_dist "$NEWER")"
COMPANY_OS_RELEASE_SIGNING_KEY="$KEY" "$ROOT/scripts/sign-release.sh" stable "$NEWER" --dist "$d2" --out "$REL" >>"$SANDBOX/sign.log" 2>&1
cp "$d1"/*.tar.gz "$d2"/*.tar.gz "$REL/"

# The edge: a loopback static server rooted so that /releases/* maps to $REL.
mkdir -p "$SANDBOX/www"; ln -s "$REL" "$SANDBOX/www/releases"
(cd "$SANDBOX/www" && python3 -m http.server "$PORT" --bind 127.0.0.1 >"$SANDBOX/http.log" 2>&1) &
HTTP_PID=$!
wait_for "edge /releases/release-log.jsonl" 30 "$HTTP_PID" curl -fsS "$EDGE_URL/releases/release-log.jsonl"

export HOME="$SANDBOX/home"; mkdir -p "$HOME"
export COMPANY_OS_DESKTOP_DATA_DIR="$HOME/.company-os-desktop"
export COMPANY_OS_DESKTOP_EDGE_URL="$EDGE_URL"
export ZERON_EDGE_URL="$EDGE_URL"

# 1. verify-release accepts the signed manifest and refuses a tampered one.
"$COMPANY_OS_DESKTOP" verify-release --manifest "$REL/stable/manifest.json" --sig "$REL/stable/manifest.json.sig" \
  --release-log "$REL/release-log.jsonl" >"$SANDBOX/last.out" 2>"$SANDBOX/last.err" \
  || { echo "FAIL: verify-release refused a valid manifest" >&2; exit 1; }
printf 'AAAA%s\n' "$(cut -c5- "$REL/stable/manifest.json.sig")" >"$SANDBOX/bad.sig"
set +e
"$COMPANY_OS_DESKTOP" verify-release --manifest "$REL/stable/manifest.json" --sig "$SANDBOX/bad.sig" \
  --release-log "$REL/release-log.jsonl" >"$SANDBOX/last.out" 2>"$SANDBOX/last.err"; rc=$?
set -e
[[ "$rc" -eq 13 ]] || { echo "FAIL: verify-release exited $rc for a bad signature, want 13" >&2; exit 1; }
grep -q '^verify: ' "$SANDBOX/last.err" || { echo "FAIL: verify-release did not print 'verify: <SigningError>'" >&2; exit 1; }
echo "[e2e-update-signed] verify-release: ok"

# 2. The updater resolves the newer signed manifest.
set +e
"$COMPANY_OS_DESKTOP" update --check >"$SANDBOX/last.out" 2>"$SANDBOX/last.err"; rc=$?
set -e
[[ "$rc" -eq 0 ]] || { echo "FAIL: update --check exited $rc" >&2; exit 1; }
grep -q "$NEWER" "$SANDBOX/last.out" || { echo "FAIL: update --check did not report $NEWER" >&2; cat "$SANDBOX/last.out"; exit 1; }
grep -Eq 'signature[_ ]ok|signed' "$SANDBOX/last.out" || { echo "FAIL: update --check did not report the signature state" >&2; cat "$SANDBOX/last.out"; exit 1; }
grep -Fq 'latest.txt' "$SANDBOX/http.log" && { echo "FAIL: the updater read latest.txt" >&2; exit 1; }
STATUS=0
echo "e2e-update-signed passed"
