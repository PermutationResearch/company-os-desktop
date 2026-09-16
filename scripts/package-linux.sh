#!/usr/bin/env bash
# Linux packaging: build the release binary and produce
#   target/package/company-os-desktop-<version>-linux-<arch>.tar.gz
# containing the binary, the .desktop entry, and the icon, plus an install.sh
# that drops them into ~/.local (XDG) paths.
#
# Usage: scripts/package-linux.sh
# Env:   PROFILE=debug for a fast unoptimized package (CI smoke); default release.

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
install -m 644 "$ROOT/dist/zeron.desktop" "$STAGE/company-os-desktop.desktop"
install -m 644 "$ROOT/dist/zeron.png" "$STAGE/company-os-desktop.png"

cat >"$STAGE/install.sh" <<'INSTALL'
#!/usr/bin/env bash
# Install Company OS Desktop into ~/.local (no root needed).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
install -Dm755 "$HERE/company-os-desktop" "$HOME/.local/bin/company-os-desktop"
install -Dm755 "$HERE/rtk" "$HOME/.local/lib/company-os-desktop/rtk"
install -Dm644 "$HERE/RTK-LICENSE" "$HOME/.local/share/licenses/company-os-desktop/RTK-LICENSE"
install -Dm644 "$HERE/company-os-desktop.desktop" "$HOME/.local/share/applications/company-os-desktop.desktop"
install -Dm644 "$HERE/company-os-desktop.png" "$HOME/.local/share/icons/hicolor/1024x1024/apps/company-os-desktop.png"
command -v update-desktop-database >/dev/null 2>&1 \
  && update-desktop-database "$HOME/.local/share/applications" || true
echo "Installed. Make sure ~/.local/bin is on your PATH."
INSTALL
chmod 755 "$STAGE/install.sh"

tar -czf "$TARBALL" -C "$OUT_DIR" "$(basename "$STAGE")"
rm -rf "$STAGE"
echo "packaged: $TARBALL"
tar -tzf "$TARBALL"
