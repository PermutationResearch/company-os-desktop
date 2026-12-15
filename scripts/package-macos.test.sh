#!/usr/bin/env bash
set -euo pipefail

SCRIPT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/package-macos.sh"
TEST_TMP="$(mktemp -d)"
trap 'rm -rf -- "$TEST_TMP"' EXIT
fixture="$TEST_TMP/desktop"
artifact_target="$TEST_TMP/shared target"
real_python="$(command -v python3)"
mkdir -p "$fixture/scripts" "$fixture/dist/macos" "$fixture/crates/ui/assets/fonts/licenses" \
  "$fixture/crates/voice" "$artifact_target/release"
cp "$SCRIPT" "$fixture/scripts/package-macos.sh"
printf 'version = "0.1.0"\n' >"$fixture/Cargo.toml"
printf '__VERSION__\n' >"$fixture/dist/macos/Info.plist"
touch "$fixture/crates/ui/assets/fonts/licenses/test.txt" "$fixture/crates/voice/NOTICE.md" \
  "$fixture/THIRD_PARTY_NOTICES.md" "$fixture/LICENSE"
printf '#!/bin/sh\nprintf "shared artifact\\n"\n' >"$artifact_target/release/zeron"
chmod +x "$artifact_target/release/zeron"

export TEST_REAL_PYTHON="$real_python"
cargo() {
  case "$1" in
    metadata) "$TEST_REAL_PYTHON" -c 'import json,os; print(json.dumps({"target_directory":os.environ["CARGO_TARGET_DIR"]}))' ;;
    build) : ;;
    *) return 1 ;;
  esac
}
python3() {
  if [[ "${1:-}" == "-c" && "$2" == *'json.load'* ]]; then
    "$TEST_REAL_PYTHON" "$@"
  fi
# dmgbuild and the macOS image tooling are external to the artifact lookup seam.
  return 0
}
sips() { :; }
iconutil() { :; }
codesign() { :; }
tiffutil() { :; }
export -f cargo python3 sips iconutil codesign tiffutil
env CARGO_TARGET_DIR="$artifact_target" \
  CODESIGN_IDENTITY= NOTARY_KEY_PATH= NOTARY_KEY_ID= NOTARY_ISSUER_ID= \
  bash "$fixture/scripts/package-macos.sh"
cmp "$artifact_target/release/zeron" "$artifact_target/package/Zeron.app/Contents/MacOS/zeron"
[[ -f "$artifact_target/package/zeron-0.1.0-macos-$(uname -m)-app.tar.gz" ]]
[[ ! -e "$fixture/target" ]]
printf '%s\n' 'macOS package shared-target test passed'
