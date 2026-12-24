#!/bin/sh
# Company OS Desktop uninstaller (POSIX sh) — the shell twin of
# `company-os-desktop uninstall [--purge] [--yes]` (contract §3.6), for hosts
# where the binary is already gone or broken.
#
# Removes the daemon unit/plist, the managed app, both CLI symlinks, the
# .desktop entry, rpc-token, install.json, policy/ and ALWAYS the device
# credential, the device keypair and enrollment.json (best-effort deregister
# through the binary first). Keeps profiles/, device-id and secrets/ (provider
# logins) unless --purge, which also removes the whole data dir, the Keychain
# items and the telemetry queue. Never touches ~/.hsmii or the Docker stack.
set -eu

LAUNCHD_LABEL="com.hsmii.companyos.desktop"
SYSTEMD_UNIT="company-os-desktop.service"
BUNDLE_NAME="Company OS.app"
BIN_NAME="company-os-desktop"
ALIAS_NAME="zeron"
DATA_DIR="${COMPANY_OS_DESKTOP_DATA_DIR:-${ZERON_DATA_DIR:-$HOME/.company-os-desktop}}"
KEYCHAIN_ITEMS="device-credential device-key device-seal-key rpc-token telemetry-install-id"

PURGE=0
YES=0
while [ $# -gt 0 ]; do
  case "$1" in
    --purge) PURGE=1; shift ;;
    --yes | -y) YES=1; shift ;;
    -h | --help)
      echo "usage: sh uninstall.sh [--purge] [--yes]"
      exit 0 ;;
    *)
      echo "uninstall: unknown flag: $1" >&2
      echo "repair: sh uninstall.sh --help" >&2
      exit 2 ;;
  esac
done

log() { printf '%s\n' "$*" >&2; }
have() { command -v "$1" >/dev/null 2>&1; }

if [ "$YES" -eq 0 ]; then
  if [ -t 0 ]; then
    if [ "$PURGE" -eq 1 ]; then
      printf 'Remove Company OS Desktop AND all local data (profiles, secrets, telemetry)? [y/N] ' >&2
    else
      printf 'Remove Company OS Desktop (profiles and provider logins are kept)? [y/N] ' >&2
    fi
    read -r answer
    case "$answer" in
      y | Y | yes | YES) ;;
      *) log "aborted"; exit 0 ;;
    esac
  else
    log "uninstall: refusing to run without --yes on a non-interactive stdin"
    log "repair: sh uninstall.sh --yes"
    exit 2
  fi
fi

BIN=""
for candidate in "$HOME/.local/bin/$BIN_NAME" "$DATA_DIR/app/current/$BIN_NAME" \
  "$HOME/Applications/$BUNDLE_NAME/Contents/MacOS/$BIN_NAME"; do
  if [ -x "$candidate" ]; then BIN=$candidate; break; fi
done

# 1. Deregister while the credential still exists (best effort, never fatal).
if [ -n "$BIN" ] && [ -f "$DATA_DIR/enrollment.json" ]; then
  "$BIN" unenroll --yes >/dev/null 2>&1 || log "note: deregister failed; the server keeps a stale device row"
fi

# 2. Daemon: the binary owns the unit; fall back to the service manager only
#    when the binary is unusable.
if [ -n "$BIN" ] && "$BIN" daemon uninstall >/dev/null 2>&1; then
  :
else
  case "$(uname -s)" in
    Darwin)
      plist="$HOME/Library/LaunchAgents/$LAUNCHD_LABEL.plist"
      if have launchctl; then
        launchctl bootout "gui/$(id -u)/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
      fi
      rm -f "$plist" ;;
    Linux)
      unit="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/$SYSTEMD_UNIT"
      if have systemctl; then
        systemctl --user disable --now "$SYSTEMD_UNIT" >/dev/null 2>&1 || true
      fi
      rm -f "$unit"
      if have systemctl; then
        systemctl --user daemon-reload >/dev/null 2>&1 || true
      fi ;;
  esac
fi

# 3. App, links and desktop entry.
for link in "$HOME/.local/bin/$BIN_NAME" "$HOME/.local/bin/$ALIAS_NAME"; do
  if [ -L "$link" ]; then
    target=$(readlink "$link" || true)
    case "$target" in
      "$DATA_DIR/app/"* | "$HOME/Applications/$BUNDLE_NAME/"*) rm -f "$link" ;;
      *) log "note: $link is not ours; left in place" ;;
    esac
  fi
done
rm -rf "$DATA_DIR/app"
rm -rf "$HOME/Applications/$BUNDLE_NAME"
rm -f "$HOME/.local/share/applications/$BIN_NAME.desktop"

# 4. Per-install state and the device identity material (always).
rm -f "$DATA_DIR/rpc-token" "$DATA_DIR/install.json" "$DATA_DIR/install.lock" "$DATA_DIR/enrollment.json"
rm -rf "$DATA_DIR/policy"
for secret in "$DATA_DIR"/secrets/device-*; do
  [ -e "$secret" ] && rm -f "$secret"
done
if [ "$(uname -s)" = "Darwin" ] && have security; then
  for item in device-credential device-key device-seal-key; do
    security delete-generic-password -s "$LAUNCHD_LABEL.$item" >/dev/null 2>&1 || true
  done
fi

# 5. --purge: everything else that is ours.
if [ "$PURGE" -eq 1 ]; then
  if [ "$(uname -s)" = "Darwin" ] && have security; then
    for item in $KEYCHAIN_ITEMS; do
      security delete-generic-password -s "$LAUNCHD_LABEL.$item" >/dev/null 2>&1 || true
    done
  fi
  rm -rf "$DATA_DIR"
  log "removed $DATA_DIR"
else
  rm -rf "$DATA_DIR/updates" "$DATA_DIR/logs"
  log "kept $DATA_DIR/profiles, device-id and secrets/ (re-run with --purge to remove them)"
fi

log "Company OS Desktop removed."
log "The server stack is separate; to remove it: $(printf '%s' 'curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash -s -- --uninstall')"
exit 0
