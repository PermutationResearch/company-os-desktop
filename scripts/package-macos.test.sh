#!/usr/bin/env bash
# Package a fixture through the real script with the compiler, signer, network
# and image tools stubbed, then check the bundle and that both build-folder
# layouts work. Runs on macOS: it uses the real PlistBuddy, plutil and node.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TEST_TMP="$(mktemp -d)"
trap 'rm -rf -- "$TEST_TMP"' EXIT
fixture="$TEST_TMP/desktop"
stack="$TEST_TMP/company-os"
artifact_target="$TEST_TMP/shared target"
artifact="$artifact_target/aarch64-apple-darwin/release/company-os-desktop"
real_python="$(command -v python3)"
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$fixture/scripts" "$fixture/dist/macos" "$fixture/install/macos" "$stack" \
  "$fixture/crates/ui/assets/fonts/licenses" "$fixture/crates/voice" "$(dirname "$artifact")"
cp "$ROOT/scripts/package-macos.sh" "$ROOT/scripts/build-icns.mjs" \
  "$ROOT/scripts/build-reproducible-app-tar.py" "$fixture/scripts/"
cp "$ROOT/dist/macos/Info.plist" "$ROOT/dist/macos/icon-1024.png" "$fixture/dist/macos/"
cp "$ROOT/install/macos/Info.plist.additions" "$fixture/install/macos/"
printf 'version = "0.1.0"\n' >"$fixture/Cargo.toml"
touch "$fixture/crates/ui/assets/fonts/licenses/test.txt" "$fixture/crates/voice/NOTICE.md" \
  "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/LICENSE" \
  "$stack/install.sh" "$stack/docker-compose.company-os.yml" "$stack/docker-compose.credential-gateway.yml"
printf '#!/bin/sh\nprintf "shared artifact\\n"\n' >"$artifact"
chmod +x "$artifact"
cat >"$fixture/scripts/fetch-rtk.sh" <<'RTK'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$(dirname "$1")" "$(dirname "$2")"
printf 'rtk fixture\n' >"$1"
printf 'rtk license\n' >"$2"
RTK
chmod +x "$fixture/scripts/fetch-rtk.sh"

export TEST_REAL_PYTHON="$real_python" SIGN_LOG="$TEST_TMP/codesign.log"
cargo() {
  case "$1" in
    metadata) "$TEST_REAL_PYTHON" -c 'import json,os; print(json.dumps({"target_directory":os.environ["CARGO_TARGET_DIR"]}))' ;;
    build) [[ "$*" == *'-p company-os-desktop'* ]] ;;
    *) return 1 ;;
  esac
}
python3() {
  # dmgbuild is external to this test; the target lookup and the archive are not.
  if [[ "${1:-}" == *.py || ("${1:-}" == "-c" && "$2" == *'json.load'*) ]]; then
    "$TEST_REAL_PYTHON" "$@"
  fi
  return 0
}
codesign() { printf '%s\n' "$*" >>"$SIGN_LOG"; }
tiffutil() { :; }
export -f cargo python3 codesign tiffutil
package() {
  env HSMII_ROOT="$stack" CARGO_TARGET_DIR="$artifact_target" SOURCE_DATE_EPOCH=1700000000 \
    NOTARY_KEY_PATH='' NOTARY_KEY_ID='' NOTARY_ISSUER_ID='' "$@" \
    bash "$fixture/scripts/package-macos.sh"
}

if package CODESIGN_IDENTITY='' ALLOW_ADHOC=0 >"$TEST_TMP/unsigned.log" 2>&1; then
  fail 'an unsigned package must be refused unless ALLOW_ADHOC=1'
fi
grep -q 'CODESIGN_IDENTITY is unset' "$TEST_TMP/unsigned.log" || {
  cat "$TEST_TMP/unsigned.log" >&2
  fail 'the unsigned package failed for another reason'
}

package CODESIGN_IDENTITY='' ALLOW_ADHOC=1
app="$artifact_target/package/Company OS.app"
plist() { /usr/libexec/PlistBuddy -c "Print :$1" "$app/Contents/Info.plist"; }
cmp "$artifact" "$app/Contents/MacOS/$(plist CFBundleExecutable)" || fail 'the plist must name the bundled program'
[[ -s "$app/Contents/Resources/$(plist CFBundleIconFile)" ]] || fail 'the plist must name the bundled icon'
[[ "$(plist CFBundleShortVersionString)" == 0.1.0 ]] || fail 'the version must be filled in'
for want in bin/rtk licenses/rtk/LICENSE licenses/fonts/test.txt licenses/parakeet-v3.txt \
  licenses/THIRD_PARTY_NOTICES.md licenses/LICENSE company-os-stack/install.sh; do
  [[ -e "$app/Contents/Resources/$want" ]] || fail "missing from the bundle: $want"
done
[[ -f "$artifact_target/package/company-os-desktop-0.1.0-macos-arm64-app.tar.gz" ]] || fail 'missing updater archive'
[[ ! -e "$fixture/target" ]] || fail 'must honor the shared build folder'

: >"$SIGN_LOG"
package CODESIGN_IDENTITY='Developer ID Application: Test'
grep -n -- '--options runtime.*bin/rtk$' "$SIGN_LOG" | grep -q '^1:' || fail 'rtk must be signed before the app that seals it'
printf '%s\n' 'macOS package test passed'
