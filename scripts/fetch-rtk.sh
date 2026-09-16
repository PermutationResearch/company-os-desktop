#!/usr/bin/env bash
# Fetch the exact RTK release Company OS Desktop ships and verify every byte.
set -euo pipefail

[[ $# -eq 2 ]] || {
  echo 'Usage: fetch-rtk.sh DESTINATION_BINARY DESTINATION_LICENSE' >&2
  exit 2
}

readonly DESTINATION_BINARY="$1"
readonly DESTINATION_LICENSE="$2"
readonly RTK_VERSION="0.49.0"
readonly LICENSE_SHA256="4044ade9c21d8b084d3d16a03375cf3b7e166b946a327bb37a3fbbdb53287cfd"

case "$(uname -s):$(uname -m)" in
  Darwin:arm64)
    archive="rtk-aarch64-apple-darwin.tar.gz"
    archive_sha256="bbbfebabb22686993a80da731aa4d5d35116fb8ae24abb00608efa028e13ae01"
    ;;
  Darwin:x86_64)
    archive="rtk-x86_64-apple-darwin.tar.gz"
    archive_sha256="d297388f4a8a786e79abe5f55b80451725bfe8c5835b4736c05d7cff4d68f627"
    ;;
  Linux:aarch64|Linux:arm64)
    archive="rtk-aarch64-unknown-linux-gnu.tar.gz"
    archive_sha256="c8ea4b6560841e73157c134fd4a3293914c6ede42e786ee985cf491fde691ba7"
    ;;
  Linux:x86_64|Linux:amd64)
    archive="rtk-x86_64-unknown-linux-musl.tar.gz"
    archive_sha256="7278231dfd7e6a730a4ab7f847b195bcf02289c2d57622b0dab75a6411100c8f"
    ;;
  *)
    echo "Unsupported RTK desktop platform: $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

command -v curl >/dev/null 2>&1 || { echo 'curl is required to fetch RTK' >&2; exit 1; }
command -v tar >/dev/null 2>&1 || { echo 'tar is required to unpack RTK' >&2; exit 1; }

verify_sha256() {
  local expected="$1"
  local file="$2"
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s  %s\n' "$expected" "$file" | sha256sum --check --strict
  elif command -v shasum >/dev/null 2>&1; then
    printf '%s  %s\n' "$expected" "$file" | shasum -a 256 --check --strict
  else
    echo 'sha256sum or shasum is required to verify RTK' >&2
    return 1
  fi
}

download_dir="$(mktemp -d "${TMPDIR:-/tmp}/company-os-rtk.XXXXXX")"
cleanup() { rm -rf -- "$download_dir"; }
trap cleanup EXIT

curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
  "https://github.com/rtk-ai/rtk/releases/download/v${RTK_VERSION}/${archive}" \
  --output "$download_dir/$archive"
verify_sha256 "$archive_sha256" "$download_dir/$archive"
tar -xzf "$download_dir/$archive" -C "$download_dir"
"$download_dir/rtk" --version | grep -F "rtk ${RTK_VERSION}" >/dev/null

curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
  "https://raw.githubusercontent.com/rtk-ai/rtk/v${RTK_VERSION}/LICENSE" \
  --output "$download_dir/LICENSE"
verify_sha256 "$LICENSE_SHA256" "$download_dir/LICENSE"

mkdir -p "$(dirname "$DESTINATION_BINARY")" "$(dirname "$DESTINATION_LICENSE")"
install -m 0755 "$download_dir/rtk" "$DESTINATION_BINARY"
install -m 0644 "$download_dir/LICENSE" "$DESTINATION_LICENSE"
