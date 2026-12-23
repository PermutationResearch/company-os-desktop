#!/usr/bin/env bash
# macOS packaging: build the release binary for the host arch and produce
#   target/package/company-os-desktop-<version>-macos-<arch>.dmg
#   target/package/company-os-desktop-<version>-macos-<arch>-app.tar.gz
# containing Company OS.app (unsigned unless CODESIGN_IDENTITY is set).
#
# Usage: scripts/package-macos.sh
# Env:   CODESIGN_IDENTITY="Developer ID Application: …" to sign the bundle.
#        Without it the script FAILS CLOSED: the curl installer's macOS gate
#        (codesign Team ID + spctl, contract §3.2 step 6) rejects an ad-hoc
#        bundle, so an unsigned package is only useful for local development
#        and must be asked for explicitly with ALLOW_ADHOC=1.
#        NOTARY_KEY_PATH + NOTARY_KEY_ID + NOTARY_ISSUER_ID — App Store Connect
#        API key (.p8) for notarization; all three set → notarize + staple the
#        app and the dmg, which removes the Gatekeeper warning entirely.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HSMII_ROOT="${HSMII_ROOT:-$ROOT/../..}"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
ARCH="arm64"
RUST_TARGET="aarch64-apple-darwin"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$HSMII_ROOT" show -s --format=%ct HEAD)}"
[[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]] || { echo "package-macos: SOURCE_DATE_EPOCH must be an integer" >&2; exit 2; }
export SOURCE_DATE_EPOCH ZERO_AR_DATE=1 COPYFILE_DISABLE=1 LC_ALL=C TZ=UTC
TARGET_DIR="$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
OUT_DIR="$TARGET_DIR/package"
APP="$OUT_DIR/Company OS.app"
DMG="$OUT_DIR/company-os-desktop-$VERSION-macos-$ARCH.dmg"
APP_TARBALL="$OUT_DIR/company-os-desktop-$VERSION-macos-$ARCH-app.tar.gz"

cd "$ROOT"
cargo build --locked --release --target "$RUST_TARGET" -p company-os-desktop

rm -rf "$APP" "$DMG" "$APP_TARBALL"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$TARGET_DIR/$RUST_TARGET/release/company-os-desktop" "$APP/Contents/MacOS/company-os-desktop"
STACK_RESOURCES="$APP/Contents/Resources/company-os-stack"
mkdir -p "$STACK_RESOURCES"
install -m 755 "$HSMII_ROOT/install.sh" "$STACK_RESOURCES/install.sh"
install -m 644 "$HSMII_ROOT/docker-compose.company-os.yml" \
  "$STACK_RESOURCES/docker-compose.company-os.yml"
install -m 644 "$HSMII_ROOT/docker-compose.credential-gateway.yml" \
  "$STACK_RESOURCES/docker-compose.credential-gateway.yml"
"$ROOT/scripts/fetch-rtk.sh" \
  "$APP/Contents/Resources/bin/rtk" \
  "$APP/Contents/Resources/licenses/rtk/LICENSE"
mkdir -p "$APP/Contents/Resources/licenses/fonts"
cp "$ROOT/crates/ui/assets/fonts/licenses/"* "$APP/Contents/Resources/licenses/fonts/"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$ROOT/LICENSE" "$APP/Contents/Resources/licenses/"
cp "$ROOT/crates/voice/NOTICE.md" "$APP/Contents/Resources/licenses/parakeet-v3.txt"
sed "s/__VERSION__/$VERSION/" "$ROOT/dist/macos/Info.plist" >"$APP/Contents/Info.plist"
# Merge the fork's keys (bundle id, zeron:// URL type, PPPC usage strings) —
# install/macos/Info.plist.additions is a complete plist so PlistBuddy can
# parse it; Merge adds its top-level keys without disturbing the base plist.
# Keys that already exist in the base are deleted first so the fork's value wins.
for key in CFBundleIdentifier CFBundleURLTypes LSApplicationCategoryType; do
  /usr/libexec/PlistBuddy -c "Delete :$key" "$APP/Contents/Info.plist" 2>/dev/null || true
done
/usr/libexec/PlistBuddy -c "Merge $ROOT/install/macos/Info.plist.additions" "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" >/dev/null
[[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist")" == "com.hsmii.companyos.desktop" ]] \
  || { echo "package-macos: CFBundleIdentifier is not com.hsmii.companyos.desktop after the merge" >&2; exit 1; }

# Build the icon from the pre-masked macOS artwork. macOS 26's iconutil encoder
# rejects even iconsets decoded from Apple's own ICNS files, so the deterministic
# builder writes the standard PNG-backed ICNS chunks directly.
node "$ROOT/scripts/build-icns.mjs" \
  "$ROOT/dist/macos/icon-1024.png" \
  "$APP/Contents/Resources/company-os.icns"

if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  # Hardened runtime + secure timestamp are both notarization requirements.
  # (No --deep: Apple deprecated it. Notarization checks every executable, so
  # the bundled rtk is signed first, then the app that seals it.)
  codesign --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$APP/Contents/Resources/bin/rtk"
  codesign --entitlements "$ROOT/dist/macos/Zeron.entitlements" --force --options runtime --timestamp --sign "$CODESIGN_IDENTITY" "$APP"
  codesign --verify --deep --strict "$APP"
elif [[ "${ALLOW_ADHOC:-0}" == "1" ]]; then
  # Dev-only: ad-hoc signature so the app launches on Apple silicon. Such a
  # bundle never passes the installer's Team ID gate and must not be published.
  echo "package-macos: ALLOW_ADHOC=1 — ad-hoc signing; this bundle is NOT installable through install.sh" >&2
  codesign --deep --force --entitlements "$ROOT/dist/macos/Zeron.entitlements" --sign - "$APP"
else
  echo "package-macos: CODESIGN_IDENTITY is unset. Refusing to produce an ad-hoc-signed bundle:" >&2
  echo "  the curl installer rejects it (exit 13). Set CODESIGN_IDENTITY, or ALLOW_ADHOC=1 for a local dev build." >&2
  exit 13
fi

# notarize <path>: submit to Apple and wait for the verdict. A rejection may
# still exit 0 depending on the notarytool version — the `stapler staple` that
# follows each call has no ticket to attach then, and fails the build for us.
notarize() {
  xcrun notarytool submit "$1" \
    --key "$NOTARY_KEY_PATH" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER_ID" --wait
}
NOTARIZE=false
[[ -n "${NOTARY_KEY_PATH:-}" && -n "${NOTARY_KEY_ID:-}" && -n "${NOTARY_ISSUER_ID:-}" ]] && NOTARIZE=true

if $NOTARIZE; then
  # Staple the bundle BEFORE tarring it: the auto-updater swaps the .app with
  # no dmg involved, so the tarball copy must carry its own ticket to pass
  # Gatekeeper offline.
  ZIP="$OUT_DIR/company-os-notarize.zip"
  ditto -c -k --keepParent "$APP" "$ZIP"
  notarize "$ZIP"
  rm -f "$ZIP"
  xcrun stapler staple "$APP"
fi

# The auto-updater artifact. Archive metadata and gzip headers are normalized;
# the signed/stapled app bytes remain untouched.
python3 "$ROOT/scripts/build-reproducible-app-tar.py" \
  --source "$APP" \
  --output "$APP_TARBALL" \
  --epoch "$SOURCE_DATE_EPOCH"
echo "packaged: $APP_TARBALL"

# The dmg presents the classic drag-into-Applications layout over the
# ascii-hands artwork (committed renders from scripts/dmg-background.py).
# dmgbuild writes the .DS_Store (background, icon view, icon positions)
# directly — no Finder scripting, so it also works on headless CI runners.
python3 -c 'import dmgbuild' 2>/dev/null ||
  python3 -m pip install --quiet --user dmgbuild 2>/dev/null ||
  python3 -m pip install --quiet --user --break-system-packages dmgbuild

# Pair the 1x/2x background renders into a hidpi tiff so the artwork stays
# crisp on retina displays.
BG_TIFF="$OUT_DIR/dmg-background.tiff"
tiffutil -cathidpicheck "$ROOT/dist/macos/dmg-background.png" \
  "$ROOT/dist/macos/dmg-background@2x.png" -out "$BG_TIFF" >/dev/null 2>&1

APP="$APP" DMG="$DMG" BG_TIFF="$BG_TIFF" python3 - <<'PY'
import os
import dmgbuild

app = os.environ["APP"]
dmgbuild.build_dmg(
    filename=os.environ["DMG"],
    volume_name="Company OS",
    settings={
        "format": "UDZO",
        "files": [app],
        "symlinks": {"Applications": "/Applications"},
        "icon": os.path.join(app, "Contents/Resources/company-os.icns"),
        "background": os.environ["BG_TIFF"],
        "show_status_bar": False,
        "show_tab_view": False,
        "show_toolbar": False,
        "show_pathbar": False,
        "show_sidebar": False,
        "default_view": "icon-view",
        # Window and icon geometry must match scripts/dmg-background.py.
        "window_rect": ((200, 120), (660, 400)),
        "icon_size": 104,
        "text_size": 12,
        "icon_locations": {"Company OS.app": (165, 195), "Applications": (495, 195)},
    },
)
PY
rm -f "$BG_TIFF"
if $NOTARIZE; then
  notarize "$DMG"
  xcrun stapler staple "$DMG"
fi
echo "packaged: $DMG"
