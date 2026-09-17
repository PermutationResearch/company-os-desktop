#!/bin/sh
# Company OS Desktop — Jamf policy script (contract §3.8).
#
# Runs as root from a Jamf policy. Jamf passes its script parameters as
# positional arguments 4..; $4 is the console user's enrollment token (an
# ENCRYPTED parameter, decrypted by Jamf at run time), $5 the company id, $6
# the release channel. The token only ever travels on stdin into the
# installer — never on argv, never as a credential file on disk.
#
# Two-stage install because `launchctl bootstrap gui/<uid>` fails with no
# user session:
#   1. as root: system-wide bundle into /Applications (curl installer with
#      --no-daemon --no-enroll, run as the console user so every file under
#      ~/.company-os-desktop belongs to them);
#   2. a LaunchAgent bootstrap script that runs once at first login and calls
#      `company-os-desktop daemon install` (the binary is the only unit
#      writer), then enrolls with the token if one was provided.
set -eu

JAMF_TOKEN="${4:-}"
JAMF_ORG="${5:-}"
JAMF_CHANNEL="${6:-stable}"
BASE="${COMPANY_OS_DESKTOP_BASE_URL:-https://desktop.hsm-ii.com}"
LABEL="com.hsmii.companyos.desktop"
BOOTSTRAP_LABEL="$LABEL.first-login"

[ "$(id -u)" -eq 0 ] || { echo "jamf-install: must run as root" >&2; exit 15; }

console_user=$(stat -f '%Su' /dev/console)
case "$console_user" in
  '' | root | _mbsetupuser)
    echo "jamf-install: no console user session; deferring" >&2
    exit 0 ;;
esac
console_home=$(dscl . -read "/Users/$console_user" NFSHomeDirectory | awk '{print $2}')
[ -d "$console_home" ] || { echo "jamf-install: no home for $console_user" >&2; exit 15; }

# Stage 1: install the bundle and links as the console user. No daemon, no
# enrollment: both need the user's own launchd domain.
work=$(mktemp -d /tmp/cos-jamf.XXXXXX)
trap 'rm -rf "$work"' EXIT
curl -fsSL --proto '=https' --tlsv1.2 "$BASE/install.sh" -o "$work/install.sh"
chmod 0644 "$work/install.sh"
sudo -u "$console_user" -H sh "$work/install.sh" --no-daemon --no-enroll --channel "$JAMF_CHANNEL" --json \
  || { echo "jamf-install: user-scoped install failed (see the exit code above)" >&2; exit 16; }

# Stage 2: first-login bootstrap. The token, if any, is written to a root-only
# file that the bootstrap script pipes into --token-stdin and then shreds.
bootstrap_dir="/Library/Application Support/CompanyOS"
mkdir -p "$bootstrap_dir"
chmod 0755 "$bootstrap_dir"
token_file="$bootstrap_dir/.enroll-token-$console_user"
if [ -n "$JAMF_TOKEN" ]; then
  umask 077
  printf '%s\n' "$JAMF_TOKEN" >"$token_file"
  chown "$console_user" "$token_file"
  chmod 0600 "$token_file"
fi

cat >"$bootstrap_dir/first-login.sh" <<EOF
#!/bin/sh
set -eu
bin="\$HOME/.local/bin/company-os-desktop"
[ -x "\$bin" ] || exit 0
"\$bin" daemon install
token_file="$token_file"
if [ -n "$JAMF_ORG" ] && [ -f "\$token_file" ] && [ ! -f "\$HOME/.company-os-desktop/enrollment.json" ]; then
  "\$bin" enroll --org "$JAMF_ORG" --token-stdin <"\$token_file" && "\$bin" daemon restart || true
  rm -P "\$token_file" 2>/dev/null || rm -f "\$token_file"
fi
launchctl bootout "gui/\$(id -u)/$BOOTSTRAP_LABEL" 2>/dev/null || true
rm -f "\$HOME/Library/LaunchAgents/$BOOTSTRAP_LABEL.plist"
EOF
chmod 0755 "$bootstrap_dir/first-login.sh"

agents="$console_home/Library/LaunchAgents"
sudo -u "$console_user" mkdir -p "$agents"
cat >"$agents/$BOOTSTRAP_LABEL.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$BOOTSTRAP_LABEL</string>
  <key>ProgramArguments</key>
  <array><string>/bin/sh</string><string>$bootstrap_dir/first-login.sh</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
EOF
chown "$console_user" "$agents/$BOOTSTRAP_LABEL.plist"
chmod 0644 "$agents/$BOOTSTRAP_LABEL.plist"

# If the user is logged in right now, run the bootstrap immediately.
uid=$(id -u "$console_user")
launchctl bootstrap "gui/$uid" "$agents/$BOOTSTRAP_LABEL.plist" 2>/dev/null \
  || echo "jamf-install: daemon install deferred to $console_user's next login" >&2
echo "jamf-install: Company OS Desktop installed for $console_user (channel $JAMF_CHANNEL)"
