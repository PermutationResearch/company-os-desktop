#!/usr/bin/env bash
# Linux packaging: build the release binary and produce
#   target/package/company-os-desktop-<version>-linux-<arch>.tar.gz
# containing the binary, rtk, the .desktop entry (install/linux/) and the icon.
# The tarball carries no installer of its own: install/install.sh (served as
# https://<edge>/install.sh) lays it out under ~/.company-os-desktop/app/<ver>
# after verifying the signed manifest, and the binary installs its own daemon.
#
# Usage: scripts/package-linux.sh
# Env:   PROFILE=debug for a fast unoptimized package (CI smoke); default release.
#        COMPANY_OS_RELEASE_SIGNING_KEY=<pem> also emits a <tarball>.sig sidecar
#        (raw Ed25519, base64) for out-of-band checks; the release manifest
#        signed by scripts/sign-release.sh stays the client's source of truth.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
PROFILE="${PROFILE:-release}"
ARCH="$(uname -m)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
OUT_DIR="$ROOT/target/package"
STAGE="$OUT_DIR/company-os-desktop-$VERSION-linux-$ARCH"
TARBALL="$STAGE.tar.gz"

cd "$ROOT"
if [[ "$PROFILE" == "release" ]]; then
  cargo build --release -p company-os-desktop
  BIN="$ROOT/target/release/company-os-desktop"
else
  cargo build -p company-os-desktop
  BIN="$ROOT/target/debug/company-os-desktop"
fi

rm -rf "$STAGE" "$TARBALL"
mkdir -p "$STAGE"
install -m 755 "$BIN" "$STAGE/company-os-desktop"
"$ROOT/scripts/fetch-rtk.sh" "$STAGE/rtk" "$STAGE/RTK-LICENSE"
install -m 644 "$ROOT/install/linux/company-os-desktop.desktop" "$STAGE/company-os-desktop.desktop"
install -m 644 "$ROOT/dist/zeron.png" "$STAGE/company-os-desktop.png"
install -m 644 "$ROOT/LICENSE" "$ROOT/THIRD_PARTY_NOTICES.md" "$STAGE/"
mkdir -p "$STAGE/licenses/fonts"
cp "$ROOT/crates/ui/assets/fonts/licenses/"* "$STAGE/licenses/fonts/"
cp "$ROOT/crates/voice/NOTICE.md" "$STAGE/licenses/parakeet-v3.txt"

tar -czf "$TARBALL" -C "$OUT_DIR" "$(basename "$STAGE")"
rm -rf "$STAGE"

# Sidecars: sha256 always; a detached Ed25519 signature only where the
# release key is present (CI). The installer never reads either — it trusts
# the signed manifest — but they let a human verify a download by hand.
if command -v sha256sum >/dev/null 2>&1; then
  (cd "$OUT_DIR" && sha256sum "$(basename "$TARBALL")" >"$TARBALL.sha256")
else
  (cd "$OUT_DIR" && shasum -a 256 "$(basename "$TARBALL")" >"$TARBALL.sha256")
fi
if [[ -n "${COMPANY_OS_RELEASE_SIGNING_KEY:-}" ]]; then
  OPENSSL="${OPENSSL:-openssl}"
  "$OPENSSL" pkeyutl -sign -inkey "$COMPANY_OS_RELEASE_SIGNING_KEY" -rawin -in "$TARBALL" -out "$TARBALL.sig.bin"
  "$OPENSSL" base64 -A -in "$TARBALL.sig.bin" >"$TARBALL.sig"
  printf '\n' >>"$TARBALL.sig"
  rm -f "$TARBALL.sig.bin"
  echo "signed: $TARBALL.sig"
fi
echo "packaged: $TARBALL"
tar -tzf "$TARBALL"
