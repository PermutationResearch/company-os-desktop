#!/usr/bin/env bash
# Build an airgap bundle (contract §3.7):
#   company-os-desktop-<v>-airgap.tar
#     install.sh uninstall.sh
#     releases/<artifact>…                  one per --platform
#     releases/<channel>/manifest.json(.sig) releases/manifests/<v>.json(.sig)
#     releases/release-log.jsonl releases/SHA256SUMS(.sig)
#     keys/*.pub keys/KEY_IDS   sbom.cdx.json
#
# Usage: install/airgap-bundle.sh --version <v> --platform <os-arch> [--platform …]
#        [--channel stable|beta] [--releases <dir> | --base <url>] [--sbom <cdx.json>] [--out <tar>]
#
# --releases points at a local tree laid out like the edge (scripts/sign-release.sh
# output plus the artifacts); otherwise the files are fetched from --base
# (default https://desktop.hsm-ii.com). The bundle is verified on the target
# by install.sh --from-bundle <dir> with exactly the same checks as an online
# install; this script does not verify anything itself and carries no key.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERSION=""
CHANNEL="stable"
PLATFORMS=()
RELEASES=""
BASE="${COMPANY_OS_DESKTOP_BASE_URL:-https://desktop.hsm-ii.com}"
SBOM=""
OUT=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --version) VERSION="$2"; shift 2 ;;
    --platform) PLATFORMS+=("$2"); shift 2 ;;
    --channel) CHANNEL="$2"; shift 2 ;;
    --releases) RELEASES="$2"; shift 2 ;;
    --base) BASE="$2"; shift 2 ;;
    --sbom) SBOM="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "airgap-bundle: unknown flag $1" >&2; exit 2 ;;
  esac
done
[[ -n "$VERSION" && ${#PLATFORMS[@]} -gt 0 ]] || { echo "airgap-bundle: --version and at least one --platform are required" >&2; exit 2; }
OUT="${OUT:-$PWD/company-os-desktop-$VERSION-airgap.tar}"

artifact_for() { # artifact_for <os-arch>
  case "$1" in
    macos-*) echo "company-os-desktop-$VERSION-$1-app.tar.gz" ;;
    linux-*) echo "company-os-desktop-$VERSION-$1.tar.gz" ;;
    *) echo "airgap-bundle: unknown platform $1 (want linux-x86_64|linux-aarch64|macos-arm64|macos-x86_64)" >&2; exit 2 ;;
  esac
}

stage="$(mktemp -d "${TMPDIR:-/tmp}/cos-airgap.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/releases/$CHANNEL" "$stage/releases/manifests" "$stage/keys"

# fetch <releases-relative path> <dest>
fetch() {
  if [[ -n "$RELEASES" ]]; then
    [[ -f "$RELEASES/$1" ]] || { echo "airgap-bundle: missing $RELEASES/$1" >&2; exit 11; }
    cp "$RELEASES/$1" "$2"
  else
    curl -fsSL --proto '=https' --tlsv1.2 "$BASE/releases/$1" -o "$2" \
      || { echo "airgap-bundle: could not fetch $BASE/releases/$1" >&2; exit 11; }
  fi
}

fetch "manifests/$VERSION.json" "$stage/releases/manifests/$VERSION.json"
fetch "manifests/$VERSION.json.sig" "$stage/releases/manifests/$VERSION.json.sig"
# The channel alias must be THIS version's manifest so `--from-bundle` without
# --version resolves the bundled release, not whatever the channel served.
cp "$stage/releases/manifests/$VERSION.json" "$stage/releases/$CHANNEL/manifest.json"
cp "$stage/releases/manifests/$VERSION.json.sig" "$stage/releases/$CHANNEL/manifest.json.sig"
fetch "release-log.jsonl" "$stage/releases/release-log.jsonl"
fetch "SHA256SUMS" "$stage/releases/SHA256SUMS"
fetch "SHA256SUMS.sig" "$stage/releases/SHA256SUMS.sig"
for platform in "${PLATFORMS[@]}"; do
  artifact="$(artifact_for "$platform")"
  fetch "$artifact" "$stage/releases/$artifact"
done

cp "$HERE/install.sh" "$stage/install.sh"
cp "$HERE/uninstall.sh" "$stage/uninstall.sh"
cp "$HERE"/keys/*.pub "$HERE/keys/KEY_IDS" "$stage/keys/"

if [[ -n "$SBOM" ]]; then
  cp "$SBOM" "$stage/sbom.cdx.json"
else
  # No CI SBOM supplied: emit a minimal CycloneDX document that names the
  # bundled artifacts and their hashes, so the bundle is never silently SBOM-less.
  sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
  components=""
  for platform in "${PLATFORMS[@]}"; do
    artifact="$(artifact_for "$platform")"
    [[ -z "$components" ]] || components+=","
    components+="{\"type\":\"application\",\"name\":\"company-os-desktop\",\"version\":\"$VERSION\",\"purl\":\"pkg:generic/company-os-desktop@$VERSION?platform=$platform\",\"hashes\":[{\"alg\":\"SHA-256\",\"content\":\"$(sha256 "$stage/releases/$artifact")\"}]}"
  done
  printf '{"bomFormat":"CycloneDX","specVersion":"1.5","version":1,"metadata":{"component":{"type":"application","name":"company-os-desktop","version":"%s"},"properties":[{"name":"company-os:sbom","value":"artifact-only; the CI SBOM (cargo cyclonedx) was not supplied to airgap-bundle.sh"}]},"components":[%s]}\n' \
    "$VERSION" "$components" >"$stage/sbom.cdx.json"
fi

tar -cf "$OUT" -C "$stage" install.sh uninstall.sh keys releases sbom.cdx.json
echo "bundle: $OUT"
echo "on the target: tar -xf $(basename "$OUT") && sh install.sh --from-bundle \"\$PWD\""
