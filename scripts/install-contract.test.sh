#!/usr/bin/env bash
# Static contract for the installer tree (docs/management-plane-contract.md §3,
# §15): POSIX syntax, the byte-identical edge copy, the nine steps, the exit
# code table with a repair line on every path, the six-line card template, the
# pinned key material, and the strings that must never appear (upstream names,
# unit text, any skip-verification flag).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALLER="$ROOT/install/install.sh"
EDGE_COPY="$ROOT/edge/src/install.sh"
UNINSTALLER="$ROOT/install/uninstall.sh"
PS1_STUB="$ROOT/install/install.ps1"

require_text() {
  local file="$1" expected="$2"
  if ! grep -Fq -- "$expected" "$file"; then
    echo "missing contract text in ${file#$ROOT/}: $expected" >&2
    exit 1
  fi
}
reject_text() {
  local file="$1" stale="$2"
  if grep -Fq -- "$stale" "$file"; then
    echo "forbidden text in ${file#$ROOT/}: $stale" >&2
    exit 1
  fi
}

# --- syntax: bash, the host sh, and dash (real POSIX) when installed ---------
for script in "$INSTALLER" "$UNINSTALLER" "$ROOT/install/airgap-bundle.sh" "$ROOT/install/mdm/jamf-install.sh" \
  "$ROOT/scripts/sign-release.sh" "$ROOT/scripts/sync-installer.sh" "$ROOT/scripts/e2e-install.sh" \
  "$ROOT/scripts/e2e-update-signed.sh" "$ROOT"/install/tests/fakebin/* "$ROOT/install/tests/fixtures/fake-company-os-desktop"; do
  bash -n "$script"
done
for posix_script in "$INSTALLER" "$UNINSTALLER" "$ROOT/install/mdm/jamf-install.sh" "$ROOT/install/tests/fixtures/fake-company-os-desktop" "$ROOT"/install/tests/fakebin/*; do
  sh -n "$posix_script"
  if command -v dash >/dev/null 2>&1; then dash -n "$posix_script"; fi
  [[ "$(head -n 1 "$posix_script")" == "#!/bin/sh" || "$(basename "$posix_script")" == "_common" ]] || { echo "${posix_script#$ROOT/} must start with #!/bin/sh" >&2; exit 1; }
  # Bashisms: a line that starts a [[ test, declares a local, or uses the
  # `function` keyword (comments and prose are ignored by the anchors).
  if grep -nE '^[[:space:]]*(\[\[ |local [A-Za-z_]|function [A-Za-z_])|(&&|\|\||;)[[:space:]]*\[\[ ' "$posix_script" | grep -v '^[0-9]*:[[:space:]]*#'; then
    echo "bashism in ${posix_script#$ROOT/}" >&2
    exit 1
  fi
done
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck -s sh -e SC2039,SC3043 "$INSTALLER" "$UNINSTALLER"
else
  echo "note: shellcheck not installed; skipped"
fi

# --- the edge serves a byte-identical copy ----------------------------------
cmp "$INSTALLER" "$EDGE_COPY" || { echo "edge/src/install.sh differs from install/install.sh — run scripts/sync-installer.sh" >&2; exit 1; }

# --- nine labelled steps -----------------------------------------------------
for n in 1 2 3 4 5 6 7 8 9; do
  grep -Eq "^ *step $n \"" "$INSTALLER" || { echo "missing step $n" >&2; exit 1; }
done
require_text "$INSTALLER" 'log "[$STEP/9] $*"'

# --- what the script must do ------------------------------------------------
require_text "$INSTALLER" '"$BIN" daemon install'
require_text "$INSTALLER" 'daemon install --if-changed'
require_text "$INSTALLER" '~/.company-os-desktop/app'
require_text "$INSTALLER" 'manifest.json.sig'
require_text "$INSTALLER" 'releases/release-log.jsonl'
require_text "$INSTALLER" 'company-os-desktop.release-manifest.v2'
require_text "$INSTALLER" '127.0.0.1:3847/api/company/health'
require_text "$INSTALLER" 'API_BASE_DEFAULT="http://127.0.0.1:3847"'
require_text "$INSTALLER" 'verify-release --manifest "$MANIFEST" --sig "$MANIFEST_SIG" --release-log "$RELEASE_LOG"'
require_text "$INSTALLER" 'openssl pkeyutl -verify -pubin -inkey "$vs_pem" -rawin -in "$1"'
require_text "$INSTALLER" 'codesign --verify --deep --strict'
require_text "$INSTALLER" 'codesign -dv --verbose=4'
require_text "$INSTALLER" 'spctl --assess --type execute'
require_text "$INSTALLER" 'TeamIdentifier='
require_text "$INSTALLER" "--proto '=https' --tlsv1.2"
require_text "$INSTALLER" 'updates/seen-log-head'
require_text "$INSTALLER" 'updates/update-log.jsonl'
require_text "$INSTALLER" 'release_key_id'
require_text "$INSTALLER" 'curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash'
require_text "$INSTALLER" 'warning: --token is visible in shell history and ps; prefer --token-stdin'
require_text "$INSTALLER" 'release older than the last verified release; refusing rollback'
require_text "$INSTALLER" 'already installed — relinking'
require_text "$INSTALLER" 'RELEASE_PUBKEYS_B64="789aeac8:0B9N6uSsAwD1C+I/I09ESmdSa1iLlcUEV76pnS4ZFls="'
require_text "$INSTALLER" 'SPKI_PREFIX_B64="MCowBQYDK2VwAyEA"'
require_text "$INSTALLER" 'DEVELOPMENT ONLY'
require_text "$INSTALLER" 'com.hsmii.companyos.desktop'
require_text "$INSTALLER" '~/Applications/$BUNDLE_NAME'

# The pinned key in the script, the key file and KEY_IDS agree.
pem_line="$(sed -n '2p' "$ROOT/install/keys/cos-release-dev-2026.pub")"
[[ "$pem_line" == "MCowBQYDK2VwAyEA0B9N6uSsAwD1C+I/I09ESmdSa1iLlcUEV76pnS4ZFls=" ]] || { echo "keys/cos-release-dev-2026.pub does not match the script's pinned key" >&2; exit 1; }
require_text "$ROOT/install/keys/KEY_IDS" '789aeac8  cos-release-dev-2026.pub'
require_text "$ROOT/install/keys/KEY_IDS" 'DEVELOPMENT ONLY'

# --- exit-code table, each with its repair line -----------------------------
for code in 2 10 11 12 13 14 15 16 17 18 19 20 21 22; do
  grep -Eq "die $code " "$INSTALLER" || { echo "exit code $code is never used" >&2; exit 1; }
done
require_text "$INSTALLER" '"sh install.sh --help"'
require_text "$INSTALLER" 'see docs/device-plane/INSTALL.md#platforms'
require_text "$INSTALLER" 're-run; or use --from-bundle <dir>'
require_text "$INSTALLER" 're-run (partial removed)'
require_text "$INSTALLER" 'sudo apt-get install -y openssl   # OpenSSL >= 1.1.1 is required to verify releases'
require_text "$INSTALLER" 'download the notarized dmg from the release page'
require_text "$INSTALLER" '$ALIAS_NAME doctor --fix'
require_text "$INSTALLER" 'chmod 0700 ~/.company-os-desktop'
require_text "$INSTALLER" '$ALIAS_NAME daemon install'
require_text "$INSTALLER" '--credential-file <path>'
require_text "$INSTALLER" '--replace-zeron   # moves it to'
require_text "$INSTALLER" 'see docs/device-plane/WINDOWS.md'
require_text "$INSTALLER" 're-download install.sh from the release page'
require_text "$INSTALLER" 'wait; or rm ~/.company-os-desktop/install.lock if no installer runs'
require_text "$INSTALLER" '$ALIAS_NAME unenroll'
# Every non-zero exit goes through die(), which always prints the repair line.
require_text "$INSTALLER" 'log "repair: $die_repair"'
require_text "$INSTALLER" '{"ok":false,"step":%s,"code":%s,"repair":"%s"}'
if grep -En '^[^#]*\bexit [1-9]' "$INSTALLER" | grep -Ev 'exit "\$die_code"|exit 130|exit 143'; then
  echo "a non-zero exit bypasses die() (no repair line)" >&2
  exit 1
fi

# --- six-line card template ------------------------------------------------
card_lines="$(grep -c "^printf '  \(App\|Daemon\|Company\|Server\|Next\) " "$INSTALLER")"
[[ "$card_lines" == "5" ]] || { echo "card template has $card_lines detail lines, want 5 (+ the ✓ header)" >&2; exit 1; }
require_text "$INSTALLER" "printf '✓ Company OS Desktop %s installed   channel %s · signed ok (key %s) · %ss\\n'"
require_text "$INSTALLER" '{"ok":true,"card":{'

# --- what must never appear -------------------------------------------------
for forbidden in 'latest.txt' '~/.zeron' 'zeron.service' 'company-os-desktop.service' '[Unit]' 'ExecStart=' '[Service]' \
  'WantedBy=' '<plist' 'KeepAlive' 'ProgramArguments' 'launchctl bootstrap' 'systemctl --user enable' \
  '--insecure' 'skip-verif' '--no-verify' 'skip_verif' 'SKIP_VERIF' 'minisign' 'next_key' 'ZERON_EDGE_TOKEN' \
  'zeron.sh' 'ZERON_BASE_URL'; do
  reject_text "$INSTALLER" "$forbidden"
done
for forbidden in '--insecure' 'skip-verif' '--no-verify'; do
  reject_text "$UNINSTALLER" "$forbidden"
  reject_text "$ROOT/install/airgap-bundle.sh" "$forbidden"
done

# --- the Windows stub only ever exits 19 ------------------------------------
require_text "$PS1_STUB" 'exit 19'
reject_text "$PS1_STUB" 'Invoke-WebRequest'
reject_text "$PS1_STUB" 'Start-Process'
require_text "$ROOT/install/mdm/intune-install.ps1" 'exit 19'
if command -v pwsh >/dev/null 2>&1; then
  set +e; pwsh -NoProfile -File "$PS1_STUB" >/dev/null 2>&1; rc=$?; set -e
  [[ "$rc" == "19" ]] || { echo "install.ps1 exited $rc, want 19" >&2; exit 1; }
fi

# --- MDM assets ---------------------------------------------------------------
require_text "$ROOT/install/mdm/jamf-install.sh" '--no-daemon --no-enroll'
require_text "$ROOT/install/mdm/jamf-install.sh" '--token-stdin'
reject_text "$ROOT/install/mdm/jamf-install.sh" '--token "$JAMF_TOKEN"'
reject_text "$ROOT/install/mdm/jamf-install.sh" '--credential-file'
for key in OrgId ApiBase UpdateChannel ManagedBy Accessibility ScreenCapture com.apple.notificationsettings; do
  require_text "$ROOT/install/mdm/com.hsmii.companyos.desktop.mobileconfig" "$key"
done
reject_text "$ROOT/install/mdm/com.hsmii.companyos.desktop.mobileconfig" 'Token'
reject_text "$ROOT/install/mdm/com.hsmii.companyos.desktop.mobileconfig" 'policy_document'
require_text "$ROOT/install/linux/company-os-desktop.desktop" 'Exec=company-os-desktop %U'
require_text "$ROOT/install/linux/company-os-desktop.desktop" 'x-scheme-handler/zeron'
require_text "$ROOT/install/macos/Info.plist.additions" 'com.hsmii.companyos.desktop'
if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$ROOT/install/macos/Info.plist.additions" "$ROOT/install/mdm/com.hsmii.companyos.desktop.mobileconfig" >/dev/null
fi

# --- packaging + producer + workflow --------------------------------------
require_text "$ROOT/scripts/package-linux.sh" 'install/linux/company-os-desktop.desktop'
reject_text "$ROOT/scripts/package-linux.sh" "cat >\"\$STAGE/install.sh\""
reject_text "$ROOT/scripts/package-linux.sh" 'install -Dm755 "$HERE/company-os-desktop"'
require_text "$ROOT/scripts/package-macos.sh" 'Info.plist.additions'
require_text "$ROOT/scripts/package-macos.sh" 'PlistBuddy'
require_text "$ROOT/scripts/package-macos.sh" 'ALLOW_ADHOC'
require_text "$ROOT/scripts/sign-release.sh" 'COMPANY_OS_RELEASE_SIGNING_KEY'
require_text "$ROOT/scripts/sign-release.sh" 'company-os-desktop.release-manifest.v2'
require_text "$ROOT/scripts/sign-release.sh" 'release-log.jsonl'
require_text "$ROOT/scripts/sign-release.sh" 'SHA256SUMS'
reject_text "$ROOT/scripts/sign-release.sh" 'BEGIN PRIVATE KEY'
require_text "$ROOT/.github/workflows/release.yml" 'scripts/sign-release.sh'
require_text "$ROOT/.github/workflows/release.yml" 'refresh-manifests'
require_text "$ROOT/.github/workflows/release.yml" 'cargo cyclonedx'
require_text "$ROOT/.github/workflows/release.yml" 'COMPANY_OS_RELEASE_SIGNING_KEY'
require_text "$ROOT/.github/workflows/release.yml" 'latest.txt'
require_text "$ROOT/edge/src/index.ts" 'key.endsWith(".sig") ||'
require_text "$ROOT/edge/src/index.ts" 'key.endsWith(".jsonl");'

# No private key material anywhere under the installer tree.
marker="-----BEGIN "; marker+="PRIVATE KEY-----"   # split so this file never matches itself
if grep -rl -- "$marker" "$ROOT/install" "$ROOT/scripts" "$ROOT/edge/src/install.sh" 2>/dev/null | grep -q .; then
  echo "a private key is checked into the tree" >&2
  exit 1
fi

echo "install contract tests passed"
