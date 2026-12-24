#!/bin/sh
# Company OS Desktop installer (POSIX sh).
#
#   curl -fsSL https://desktop.hsm-ii.com/install.sh | sh -s -- [flags]
#
# Canonical source: install/install.sh in the desktop fork. edge/src/install.sh
# is a byte-identical copy kept in step by scripts/sync-installer.sh; the edge
# Worker serves it at /install.sh. Contract: docs/management-plane-contract.md §3.
#
# What it does, in nine steps: preflight the host, resolve a signed release
# manifest, verify the manifest and the append-only release log against the
# pinned release keys, download and checksum the artifact, stage it, run the
# platform gate (macOS: codesign Team ID + spctl, then the Apple-verified
# binary's own `verify-release`; Linux: `verify-release`), lay out the files
# and links, ask the binary to install its own daemon, then enroll and print
# the success card. Nothing downloaded executes before the manifest verifies.
#
# The script never writes a launchd plist or a systemd unit: `company-os-desktop
# daemon install` is the only unit writer, so a re-run manages the same daemon
# the binary manages. The server stack (hsm_console + Postgres) is never
# installed here; its one-liner is printed on the card when the API is absent.
#
# Trust: the release keys below are the same keys compiled into the binary
# (crates/update/src/signing.rs). They are never delivered over the manifest
# channel and there is no flag that skips verification.
set -eu

# ---------------------------------------------------------------------------
# Pinned trust material.
#
# DEVELOPMENT ONLY: cos-release-dev-2026 (key id 789aeac8). The CI-custody key
# replaces this entry before any public release; the binary must carry the
# same key ids or step 7 refuses the install (exit 20).
# Format: "<key_id>:<base64 raw 32-byte Ed25519 public key>" separated by spaces.
# ---------------------------------------------------------------------------
RELEASE_PUBKEYS_B64="789aeac8:0B9N6uSsAwD1C+I/I09ESmdSa1iLlcUEV76pnS4ZFls="
# SubjectPublicKeyInfo prefix for an Ed25519 key (12 DER bytes = 16 base64
# chars, no padding) so a PEM is the prefix + the raw key's base64 verbatim.
SPKI_PREFIX_B64="MCowBQYDK2VwAyEA"
# Apple Developer ID Team ID that must sign the macOS bundle. The placeholder
# below makes every macOS curl install fail closed (exit 13) until CI signing
# lands; COMPANY_OS_DESKTOP_TEAM_ID is a test override only.
PINNED_TEAM_ID_DEFAULT="DEVELOPMENT-TEAM-ID-UNSET"

MANIFEST_SCHEMA="company-os-desktop.release-manifest.v2"
INSTALL_SCHEMA="company-os-desktop.install.v1"
LAUNCHD_LABEL="com.hsmii.companyos.desktop"
BUNDLE_NAME="Company OS.app"
BIN_NAME="company-os-desktop"
ALIAS_NAME="zeron"
API_BASE_DEFAULT="http://127.0.0.1:3847"
API_HEALTH_PATH="/api/company/health"
SERVER_INSTALL_CMD='curl -fsSL https://raw.githubusercontent.com/HSM-II/company-os-install/main/install.sh | bash'
MIN_FREE_KIB=614400 # 600 MiB

BASE="${COMPANY_OS_DESKTOP_BASE_URL:-https://desktop.hsm-ii.com}"
DATA_DIR="${COMPANY_OS_DESKTOP_DATA_DIR:-${ZERON_DATA_DIR:-$HOME/.company-os-desktop}}"
PINNED_TEAM_ID="${COMPANY_OS_DESKTOP_TEAM_ID:-$PINNED_TEAM_ID_DEFAULT}"

# --- flags ------------------------------------------------------------------
ORG=""
CREDENTIAL_FILE=""
TOKEN_STDIN=0
TOKEN_FILE=""
TOKEN_ARGV=""
API_BASE="$API_BASE_DEFAULT"
CHANNEL="stable"
CHANNEL_EXPLICIT=0
WANT_VERSION=""
FROM_BUNDLE=""
NO_DAEMON=0
NO_ENROLL=0
REPLACE_ZERON=0
REINSTALL=0
DRY_RUN=0
JSON=0
UNINSTALL=0
PURGE=0

# --- runtime state ----------------------------------------------------------
STEP=0
START_EPOCH=$(date +%s)
WORK=""
STAGE=""
PARTIAL=""
LOCK=""
LOCK_HELD=0
PLAT_OS=""
PLAT_ARCH=""
ARTIFACT=""
MANIFEST=""
MANIFEST_SIG=""
RELEASE_LOG=""
VERSION=""
KEY_ID=""
MANIFEST_SHA256=""
LOG_HEAD=""
INSTALLED_VERSION=""
ALREADY_INSTALLED=0
SHELL_VERIFIED=0
BIN=""
APP_PATH=""
DAEMON_STATE="not installed"
DAEMON_LABEL=""
COMPANY_LINE=""
SERVER_LINE=""
INSTALL_METHOD="curl"
INSTALL_KIND=""

usage() {
  cat <<'USAGE'
usage: sh install.sh [flags]

  --org <company-uuid>        enroll after install (needs one credential source)
  --credential-file <path>    0600 enrollment bundle
  --token-stdin               short-lived enrollment token on stdin
  --token-file <path>         short-lived enrollment token in a file
  --token <t>                 discouraged: visible in shell history and ps
  --api-base <url>            Company OS API (default http://127.0.0.1:3847)
  --channel stable|beta       release channel (default stable)
  --version <v>               explicit version (the only way to downgrade)
  --from-bundle <dir>         airgap: read the release from a local bundle
  --no-daemon                 do not install the background daemon
  --no-enroll                 install only, even with --org
  --replace-zeron             move a foreign ~/.local/bin/zeron aside
  --reinstall                 re-download even when this version is installed
  --dry-run                   resolve and verify the release, change nothing
  --json                      machine-readable result on stdout
  --uninstall [--purge]       remove the desktop (keeps profiles unless --purge)
  --help                      this text

env: COMPANY_OS_DESKTOP_BASE_URL, COMPANY_OS_DESKTOP_DATA_DIR
USAGE
}

# --- output -----------------------------------------------------------------
# Progress and diagnostics go to stderr so stdout is exactly the six-line card
# (or, with --json, exactly one JSON document).
log() { printf '%s\n' "$*" >&2; }
step() {
  STEP=$1
  shift
  log "[$STEP/9] $*"
}

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

# die <code> <message> <repair>: every non-zero exit ends with a repair line.
die() {
  die_code=$1
  die_msg=$2
  die_repair=$3
  if [ "$JSON" -eq 1 ]; then
    printf '{"ok":false,"step":%s,"code":%s,"repair":"%s"}\n' \
      "$STEP" "$die_code" "$(json_escape "$die_repair")"
  fi
  log "install: $die_msg"
  log "repair: $die_repair"
  exit "$die_code"
}

# shellcheck disable=SC2317,SC2329  # run by the EXIT trap (older ShellCheck reports SC2317)
cleanup() {
  [ -n "$PARTIAL" ] && rm -f "$PARTIAL"
  [ -n "$STAGE" ] && rm -rf "$STAGE"
  [ -n "$WORK" ] && rm -rf "$WORK"
  if [ "$LOCK_HELD" -eq 1 ] && [ -n "$LOCK" ]; then rm -f "$LOCK"; fi
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# --- small helpers ----------------------------------------------------------
have() { command -v "$1" >/dev/null 2>&1; }

sha256_file() {
  if have sha256sum; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1
  fi
}
sha256_stdin() {
  if have sha256sum; then sha256sum | cut -d' ' -f1
  else shasum -a 256 | cut -d' ' -f1
  fi
}

# First string-valued JSON member named $1 in file $2. The manifest, the
# release log and doctor output are produced by serde/jq, so a key appears at
# most once per object and this needs no full JSON parser.
json_str() {
  sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$2" | head -n 1
}
json_num() {
  sed -n 's/.*"'"$1"'"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$2" | head -n 1
}
# ISO-8601 UTC timestamp -> 14-digit number for lexical-safe comparisons.
ts_num() { printf '%s' "$1" | tr -cd '0-9' | cut -c1-14; }
now_utc() { date -u +%Y-%m-%dT%H:%M:%SZ; }

write_atomic() { # write_atomic <path> (content on stdin)
  wa_tmp="$1.tmp.$$"
  cat >"$wa_tmp"
  chmod 0600 "$wa_tmp"
  mv -f "$wa_tmp" "$1"
}

# Repoint a symlink without a window where it is missing: a temp symlink is
# renamed over the old one. When the old link resolves to a directory, plain
# mv would descend into it, so GNU mv gets -T (rename(2)); BSD mv has no -T
# and falls back to unlink+symlink, which only the Linux app/current link
# would need and never hits on macOS.
link_atomic() { # link_atomic <target> <link>
  la_tmp="$2.tmp.$$"
  rm -f "$la_tmp"
  ln -s "$1" "$la_tmp"
  if [ -d "$2" ]; then
    if mv -T "$la_tmp" "$2" 2>/dev/null; then return 0; fi
    rm -f "$la_tmp"
    ln -sfn "$1" "$2"
    return 0
  fi
  mv -f "$la_tmp" "$2"
}

openssl_has_rawin() {
  have openssl || return 1
  openssl pkeyutl -help 2>&1 | grep -q -- '-rawin'
}

# fetch <relative-path> <dest>: https via curl, or a copy from the airgap
# bundle. Exit 11 wraps every network failure.
fetch() {
  fetch_rel=$1
  fetch_dest=$2
  if [ -n "$FROM_BUNDLE" ]; then
    fetch_src="${BASE#file://}/$fetch_rel"
    [ -f "$fetch_src" ] || return 1
    cp "$fetch_src" "$fetch_dest"
    return 0
  fi
  curl -fsSL --proto '=https' --tlsv1.2 "$BASE/$fetch_rel" -o "$fetch_dest"
}

# --- signature verification (Linux mandatory, macOS optional) ---------------
pinned_key_b64() { # pinned_key_b64 <key_id> -> base64 or empty
  for pk_entry in $RELEASE_PUBKEYS_B64; do
    if [ "${pk_entry%%:*}" = "$1" ]; then
      printf '%s' "${pk_entry#*:}"
      return 0
    fi
  done
  return 1
}

# verify_sig <file> <sigfile-b64> <key_id>: raw Ed25519 over the exact bytes.
verify_sig() {
  vs_b64=$(pinned_key_b64 "$3") || return 1
  vs_pem="$WORK/key-$3.pem"
  printf -- '-----BEGIN PUBLIC KEY-----\n%s%s\n-----END PUBLIC KEY-----\n' \
    "$SPKI_PREFIX_B64" "$vs_b64" >"$vs_pem"
  openssl base64 -d -A -in "$2" -out "$WORK/sig.bin" 2>/dev/null || return 1
  openssl pkeyutl -verify -pubin -inkey "$vs_pem" -rawin -in "$1" \
    -sigfile "$WORK/sig.bin" >/dev/null 2>&1
}

# verify_sig_any <file> <sigfile-b64>: any pinned key (release-log lines carry
# no key id).
verify_sig_any() {
  for vsa_entry in $RELEASE_PUBKEYS_B64; do
    verify_sig "$1" "$2" "${vsa_entry%%:*}" && return 0
  done
  return 1
}

# The release log is a hash chain: every line's `prev` is the sha256 of the
# previous full line (empty for the first line) and every line carries a
# base64 raw Ed25519 signature over its own bytes without the trailing
# `,"sig":"…"` member. The head (sha256 of the last line) is persisted after
# a successful install so a later run refuses a log that does not extend it
# (anti-rollback). Returns 1 chain/signature failure, 2 version absent,
# 3 rollback.
verify_release_log() {
  vrl_prev=""
  vrl_found=0
  vrl_seen_found=0
  vrl_seen=""
  [ -f "$DATA_DIR/updates/seen-log-head" ] && vrl_seen=$(cat "$DATA_DIR/updates/seen-log-head")
  vrl_n=0
  while IFS= read -r vrl_line || [ -n "$vrl_line" ]; do
    [ -n "$vrl_line" ] || continue
    vrl_n=$((vrl_n + 1))
    printf '%s' "$vrl_line" >"$WORK/log-line"
    vrl_line_prev=$(json_str prev "$WORK/log-line")
    [ "$vrl_line_prev" = "$vrl_prev" ] || return 1
    vrl_sig=$(printf '%s' "$vrl_line" | sed -n 's/.*,"sig":"\([^"]*\)"}$/\1/p')
    [ -n "$vrl_sig" ] || return 1
    printf '%s' "$vrl_line" | sed 's/,"sig":"[^"]*"}$/}/' >"$WORK/log-body"
    printf '%s' "$vrl_sig" >"$WORK/log-sig"
    verify_sig_any "$WORK/log-body" "$WORK/log-sig" || return 1
    # Lookup is by (version, channel): the weekly refresh-manifests job
    # re-signs manifest bytes (new expires_at) without appending a log line,
    # so the logged manifest_sha256 is an audit field, not a match key.
    if [ "$(json_str version "$WORK/log-line")" = "$VERSION" ] \
      && [ "$(json_str channel "$WORK/log-line")" = "$CHANNEL" ]; then
      vrl_found=1
    fi
    vrl_prev=$(printf '%s' "$vrl_line" | sha256_stdin)
    [ "$vrl_prev" = "$vrl_seen" ] && vrl_seen_found=1
  done <"$RELEASE_LOG"
  [ "$vrl_n" -gt 0 ] || return 1
  LOG_HEAD=$vrl_prev
  [ "$vrl_found" -eq 1 ] || return 2
  if [ -n "$vrl_seen" ] && [ "$vrl_seen_found" -eq 0 ]; then return 3; fi
  return 0
}

# --- argument parsing -------------------------------------------------------
need_arg() { [ $# -ge 2 ] || die 2 "$1 needs a value" "sh install.sh --help"; }
while [ $# -gt 0 ]; do
  case "$1" in
    --org) need_arg "$@"; ORG=$2; shift 2 ;;
    --credential-file) need_arg "$@"; CREDENTIAL_FILE=$2; shift 2 ;;
    --token-stdin) TOKEN_STDIN=1; shift ;;
    --token-file) need_arg "$@"; TOKEN_FILE=$2; shift 2 ;;
    --token) need_arg "$@"; TOKEN_ARGV=$2; shift 2 ;;
    --api-base) need_arg "$@"; API_BASE=$2; shift 2 ;;
    --channel) need_arg "$@"; CHANNEL=$2; CHANNEL_EXPLICIT=1; shift 2 ;;
    --version) need_arg "$@"; WANT_VERSION=$2; shift 2 ;;
    --from-bundle) need_arg "$@"; FROM_BUNDLE=$2; shift 2 ;;
    --no-daemon) NO_DAEMON=1; shift ;;
    --no-enroll) NO_ENROLL=1; shift ;;
    --replace-zeron) REPLACE_ZERON=1; shift ;;
    --reinstall) REINSTALL=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --json) JSON=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --purge) PURGE=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *) die 2 "unknown flag: $1" "sh install.sh --help" ;;
  esac
done

case "$CHANNEL" in
  stable | beta) ;;
  *) die 2 "--channel must be stable or beta" "sh install.sh --help" ;;
esac
if [ -n "$TOKEN_ARGV" ]; then
  log "warning: --token is visible in shell history and ps; prefer --token-stdin"
fi
if [ -n "$ORG" ] && [ "$NO_ENROLL" -eq 0 ]; then
  if [ -z "$CREDENTIAL_FILE" ] && [ "$TOKEN_STDIN" -eq 0 ] && [ -z "$TOKEN_FILE" ] && [ -z "$TOKEN_ARGV" ]; then
    die 2 "--org needs --credential-file, --token-stdin or --token-file" "sh install.sh --help"
  fi
fi
if [ -n "$FROM_BUNDLE" ]; then
  FROM_BUNDLE=$(cd "$FROM_BUNDLE" 2>/dev/null && pwd) \
    || die 2 "--from-bundle: no such directory" "sh install.sh --help"
  BASE="file://$FROM_BUNDLE"
  INSTALL_METHOD="airgap"
fi

# --- uninstall delegation ---------------------------------------------------
if [ "$UNINSTALL" -eq 1 ]; then
  un_script="$(dirname "$0")/uninstall.sh"
  un_purge=""
  [ "$PURGE" -eq 1 ] && un_purge="--purge"
  if [ -f "$un_script" ]; then
    exec sh "$un_script" --yes $un_purge
  fi
  un_bin="$HOME/.local/bin/$BIN_NAME"
  if [ -x "$un_bin" ]; then
    exec "$un_bin" uninstall --yes $un_purge
  fi
  die 2 "no uninstall.sh next to this script and no installed binary" \
    "$ALIAS_NAME uninstall --yes"
fi

# ===========================================================================
# 1/9 preflight
# ===========================================================================
step 1 "preflight"
if [ -n "${WINDIR:-}" ] || [ -n "${SYSTEMROOT:-}" ]; then
  die 19 "Windows installs are deferred" "see docs/device-plane/WINDOWS.md"
fi
uname_s=$(uname -s)
uname_m=$(uname -m)
case "$uname_s" in
  MSYS* | MINGW* | CYGWIN* | Windows_NT)
    die 19 "Windows installs are deferred" "see docs/device-plane/WINDOWS.md" ;;
  Darwin)
    PLAT_OS=macos
    case "$uname_m" in
      arm64 | aarch64) PLAT_ARCH=arm64 ;;
      x86_64) PLAT_ARCH=x86_64 ;;
      *) die 10 "unsupported macOS architecture '$uname_m'" "see docs/device-plane/INSTALL.md#platforms" ;;
    esac ;;
  Linux)
    PLAT_OS=linux
    case "$uname_m" in
      x86_64 | amd64) PLAT_ARCH=x86_64 ;;
      aarch64 | arm64) PLAT_ARCH=aarch64 ;;
      *) die 10 "unsupported Linux architecture '$uname_m'" "see docs/device-plane/INSTALL.md#platforms" ;;
    esac ;;
  *) die 10 "unsupported platform '$uname_s'" "see docs/device-plane/INSTALL.md#platforms" ;;
esac
for tool in curl tar; do
  have "$tool" || die 10 "required tool missing: $tool" "install $tool and re-run"
done
have sha256sum || have shasum || die 10 "no sha256sum or shasum" "install coreutils (sha256sum) and re-run"
if [ ! -d "$HOME" ] || [ ! -w "$HOME" ]; then
  die 15 "\$HOME is not writable" "chmod u+w $HOME"
fi

mkdir -p "$DATA_DIR" 2>/dev/null || die 15 "cannot create $DATA_DIR" "chmod 0700 ~/.company-os-desktop"
chmod 0700 "$DATA_DIR" 2>/dev/null || die 15 "cannot chmod $DATA_DIR" "chmod 0700 ~/.company-os-desktop"
[ -w "$DATA_DIR" ] || die 15 "$DATA_DIR is not writable" "chmod 0700 ~/.company-os-desktop"
mkdir -p "$DATA_DIR/updates" "$DATA_DIR/policy"

free_kib=$(df -Pk "$DATA_DIR" | awk 'NR==2 {print $4}')
case "$free_kib" in
  '' | *[!0-9]*) free_kib=0 ;;
esac
[ "$free_kib" -ge "$MIN_FREE_KIB" ] || die 14 "need 600 MiB free at $DATA_DIR (have $((free_kib / 1024)) MiB)" "$ALIAS_NAME doctor --fix"

# Install lock: O_EXCL create (set -C) is atomic on every POSIX shell; a
# stale lock whose pid is dead is reclaimed.
LOCK="$DATA_DIR/install.lock"
take_lock() {
  if (set -C; printf '%s\n' "$$" >"$LOCK") 2>/dev/null; then
    LOCK_HELD=1
    return 0
  fi
  lock_pid=$(cat "$LOCK" 2>/dev/null || true)
  case "$lock_pid" in
    '' | *[!0-9]*) return 1 ;;
  esac
  if kill -0 "$lock_pid" 2>/dev/null; then return 1; fi
  rm -f "$LOCK"
  if (set -C; printf '%s\n' "$$" >"$LOCK") 2>/dev/null; then
    LOCK_HELD=1
    return 0
  fi
  return 1
}
take_lock || die 21 "another installer holds $LOCK" "wait; or rm ~/.company-os-desktop/install.lock if no installer runs"

WORK=$(mktemp -d "$DATA_DIR/.install-work.XXXXXX")

# A foreign upstream `zeron` on PATH is not ours to overwrite.
foreign_zeron="$HOME/.local/bin/$ALIAS_NAME"
if [ -e "$foreign_zeron" ] || [ -L "$foreign_zeron" ]; then
  fz_target=""
  [ -L "$foreign_zeron" ] && fz_target=$(readlink "$foreign_zeron" || true)
  case "$fz_target" in
    "$DATA_DIR/app/current/"* | "$HOME/Applications/$BUNDLE_NAME/"*) ;;
    *)
      if [ "$REPLACE_ZERON" -eq 1 ]; then
        mv -f "$foreign_zeron" "$foreign_zeron.upstream.bak"
        log "moved foreign $foreign_zeron to $foreign_zeron.upstream.bak"
      else
        die 18 "$foreign_zeron exists and is not managed by Company OS Desktop" \
          "sh install.sh --replace-zeron   # moves it to $ALIAS_NAME.upstream.bak"
      fi ;;
  esac
fi

if [ -f "$DATA_DIR/install.json" ]; then
  INSTALLED_VERSION=$(json_str version "$DATA_DIR/install.json")
fi
if [ -n "$ORG" ] && [ -f "$DATA_DIR/enrollment.json" ]; then
  enrolled_company=$(json_str company_id "$DATA_DIR/enrollment.json")
  if [ -n "$enrolled_company" ] && [ "$enrolled_company" != "$ORG" ]; then
    die 22 "already enrolled with company $enrolled_company" "$ALIAS_NAME unenroll"
  fi
fi

# ===========================================================================
# 2/9 resolve
# ===========================================================================
step 2 "resolve  channel $CHANNEL${WANT_VERSION:+ version $WANT_VERSION}"
MANIFEST="$WORK/manifest.json"
MANIFEST_SIG="$WORK/manifest.json.sig"
RELEASE_LOG="$WORK/release-log.jsonl"
if [ -n "$WANT_VERSION" ]; then
  manifest_rel="releases/manifests/$WANT_VERSION.json"
else
  manifest_rel="releases/$CHANNEL/manifest.json"
fi
net_repair="re-run; or use --from-bundle <dir>"
fetch "$manifest_rel" "$MANIFEST" || die 11 "could not fetch $manifest_rel" "$net_repair"
fetch "$manifest_rel.sig" "$MANIFEST_SIG" || die 11 "could not fetch $manifest_rel.sig" "$net_repair"
fetch "releases/release-log.jsonl" "$RELEASE_LOG" || die 11 "could not fetch releases/release-log.jsonl" "$net_repair"

# ===========================================================================
# 3/9 verify manifest
# ===========================================================================
step 3 "verify manifest"
sig_repair="re-download install.sh from the release page"
if [ "$PLAT_OS" = "linux" ]; then
  openssl_has_rawin || die 13 "no usable openssl to verify the release" \
    "sudo apt-get install -y openssl   # OpenSSL >= 1.1.1 is required to verify releases"
fi
schema=$(json_str schema "$MANIFEST")
[ "$schema" = "$MANIFEST_SCHEMA" ] || die 13 "manifest schema '$schema' is not $MANIFEST_SCHEMA" "$sig_repair"
VERSION=$(json_str version "$MANIFEST")
[ -n "$VERSION" ] || die 13 "manifest carries no version" "$sig_repair"
if [ -n "$WANT_VERSION" ] && [ "$WANT_VERSION" != "$VERSION" ]; then
  die 13 "manifest version $VERSION is not the requested $WANT_VERSION" "$sig_repair"
fi
m_channel=$(json_str channel "$MANIFEST")
if [ "$m_channel" != "$CHANNEL" ]; then
  if [ -n "$WANT_VERSION" ] && [ "$CHANNEL_EXPLICIT" -eq 0 ]; then
    CHANNEL=$m_channel
  else
    die 13 "manifest channel '$m_channel' is not the requested '$CHANNEL'" "$sig_repair"
  fi
fi
KEY_ID=$(json_str key_id "$MANIFEST")
pinned_key_b64 "$KEY_ID" >/dev/null || die 13 "manifest key id '$KEY_ID' is not a pinned release key" "$sig_repair"
expires_at=$(json_str expires_at "$MANIFEST")
[ -n "$expires_at" ] || die 13 "manifest carries no expires_at" "$sig_repair"
if [ "$(ts_num "$expires_at")" -le "$(ts_num "$(now_utc)")" ]; then
  die 13 "manifest expired at $expires_at" "re-run later; the release channel re-signs manifests weekly"
fi
MANIFEST_SHA256=$(sha256_file "$MANIFEST")

if openssl_has_rawin; then
  verify_sig "$MANIFEST" "$MANIFEST_SIG" "$KEY_ID" || die 13 "manifest signature does not verify under key $KEY_ID" "$sig_repair"
  SHELL_VERIFIED=1
elif [ "$PLAT_OS" = "linux" ]; then
  die 13 "no usable openssl to verify the release" \
    "sudo apt-get install -y openssl   # OpenSSL >= 1.1.1 is required to verify releases"
else
  log "note: openssl without -rawin; the codesign gate and verify-release are the verifiers on macOS"
fi

if [ "$SHELL_VERIFIED" -eq 1 ]; then
  set +e
  verify_release_log
  vrl_rc=$?
  set -e
  case "$vrl_rc" in
    0) ;;
    2) die 13 "version $VERSION is not in the release log" "$sig_repair" ;;
    3) die 13 "release older than the last verified release; refusing rollback" "$sig_repair" ;;
    *) die 13 "release log chain does not verify" "$sig_repair" ;;
  esac
fi

if [ -n "$INSTALLED_VERSION" ] && [ -z "$WANT_VERSION" ]; then
  # Same tuple compare as crates/update::version_newer: refuse a silent downgrade.
  newest=$(printf '%s\n%s\n' "$INSTALLED_VERSION" "$VERSION" | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)
  if [ "$newest" != "$VERSION" ] && [ "$INSTALLED_VERSION" != "$VERSION" ]; then
    die 13 "release older than the last verified release; refusing rollback (installed $INSTALLED_VERSION, channel offers $VERSION)" \
      "sh install.sh --version $VERSION   # explicit downgrade"
  fi
fi

if [ "$PLAT_OS" = "macos" ]; then
  ARTIFACT="$BIN_NAME-$VERSION-macos-$PLAT_ARCH-app.tar.gz"
else
  ARTIFACT="$BIN_NAME-$VERSION-linux-$PLAT_ARCH.tar.gz"
fi
sed -n 's/.*"'"$ARTIFACT"'"[[:space:]]*:[[:space:]]*{\([^}]*\)}.*/\1/p' "$MANIFEST" | head -n 1 >"$WORK/artifact-meta"
[ -s "$WORK/artifact-meta" ] || die 13 "manifest has no entry for $ARTIFACT" "$sig_repair"
want_sha=$(json_str sha256 "$WORK/artifact-meta")
want_size=$(json_num size "$WORK/artifact-meta")
if [ -z "$want_sha" ] || [ -z "$want_size" ]; then
  die 13 "manifest entry for $ARTIFACT lacks sha256 or size" "$sig_repair"
fi

if [ "$INSTALLED_VERSION" = "$VERSION" ] && [ "$REINSTALL" -eq 0 ]; then
  ALREADY_INSTALLED=1
  log "$BIN_NAME $VERSION already installed — relinking"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  log "dry-run: would install $BIN_NAME $VERSION ($ARTIFACT, key $KEY_ID) into $DATA_DIR; nothing changed"
  if [ "$JSON" -eq 1 ]; then
    printf '{"ok":true,"dry_run":true,"version":"%s","channel":"%s","key_id":"%s","artifact":"%s"}\n' \
      "$VERSION" "$CHANNEL" "$KEY_ID" "$ARTIFACT"
  fi
  exit 0
fi

# ===========================================================================
# 4/9 download + checksum
# ===========================================================================
if [ "$ALREADY_INSTALLED" -eq 1 ]; then
  step 4 "download  skipped (already installed)"
  step 5 "stage  skipped"
  step 6 "platform gate  skipped"
else
  step 4 "download  $ARTIFACT"
  PARTIAL="$WORK/$ARTIFACT.partial"
  fetch "releases/$ARTIFACT" "$PARTIAL" || die 11 "could not download $ARTIFACT" "$net_repair"
  got_size=$(wc -c <"$PARTIAL" | tr -d ' ')
  if [ "$got_size" != "$want_size" ]; then
    rm -f "$PARTIAL"
    die 12 "$ARTIFACT size $got_size != manifest $want_size" "re-run (partial removed)"
  fi
  got_sha=$(sha256_file "$PARTIAL")
  if [ "$got_sha" != "$want_sha" ]; then
    rm -f "$PARTIAL"
    die 12 "$ARTIFACT sha256 mismatch" "re-run (partial removed)"
  fi
  mv -f "$PARTIAL" "$WORK/$ARTIFACT"
  PARTIAL=""

  # =========================================================================
  # 5/9 stage (same filesystem as the target so the flip is a rename)
  # =========================================================================
  step 5 "stage"
  STAGE=$(mktemp -d "$DATA_DIR/.stage.XXXXXX")
  if [ "$PLAT_OS" = "macos" ]; then
    tar -xzf "$WORK/$ARTIFACT" -C "$STAGE" || die 12 "could not extract $ARTIFACT" "re-run (partial removed)"
    STAGED_APP="$STAGE/$BUNDLE_NAME"
    STAGED_BIN="$STAGED_APP/Contents/MacOS/$BIN_NAME"
  else
    mkdir -p "$STAGE/$VERSION"
    tar -xzf "$WORK/$ARTIFACT" -C "$STAGE/$VERSION" --strip-components=1 \
      || die 12 "could not extract $ARTIFACT" "re-run (partial removed)"
    STAGED_BIN="$STAGE/$VERSION/$BIN_NAME"
  fi
  [ -f "$STAGED_BIN" ] || die 12 "$ARTIFACT does not contain $BIN_NAME" "re-run (partial removed)"
  chmod 0755 "$STAGED_BIN"

  # =========================================================================
  # 6/9 platform gate — nothing from the tarball runs before this passes
  # =========================================================================
  step 6 "platform gate"
  if [ "$PLAT_OS" = "macos" ]; then
    mac_repair="download the notarized dmg from the release page"
    # shellcheck disable=SC2015  # die runs when either tool is missing, as intended
    have codesign && have spctl || die 13 "codesign/spctl not found" "$mac_repair"
    codesign --verify --deep --strict "$STAGED_APP" >/dev/null 2>&1 \
      || die 13 "codesign verification failed for $BUNDLE_NAME" "$mac_repair"
    team_id=$(codesign -dv --verbose=4 "$STAGED_APP" 2>&1 | sed -n 's/^TeamIdentifier=//p' | head -n 1)
    if [ -z "$team_id" ] || [ "$team_id" != "$PINNED_TEAM_ID" ]; then
      die 13 "bundle Team ID '${team_id:-none}' is not the pinned Team ID" "$mac_repair"
    fi
    spctl --assess --type execute "$STAGED_APP" >/dev/null 2>&1 \
      || die 13 "Gatekeeper assessment failed (not notarized?)" "$mac_repair"
  fi
  "$STAGED_BIN" verify-release --manifest "$MANIFEST" --sig "$MANIFEST_SIG" --release-log "$RELEASE_LOG" >&2 \
    || die 13 "verify-release refused the manifest" "$sig_repair"
fi

# ===========================================================================
# 7/9 layout + links
# ===========================================================================
step 7 "layout + links"
mkdir -p "$HOME/.local/bin"
if [ "$PLAT_OS" = "macos" ]; then
  INSTALL_KIND="mac_app"
  mkdir -p "$HOME/Applications"
  APP_PATH="$HOME/Applications/$BUNDLE_NAME"
  BIN="$APP_PATH/Contents/MacOS/$BIN_NAME"
else
  INSTALL_KIND="managed"
  APP_PATH="$DATA_DIR/app/$VERSION"
  BIN="$DATA_DIR/app/current/$BIN_NAME"
fi

if [ "$ALREADY_INSTALLED" -eq 0 ]; then
  # Cross-check before anything is flipped: the binary must carry the same
  # release key this script pinned, otherwise one of them is not ours.
  "$STAGED_BIN" doctor --json >"$WORK/doctor-staged.json" 2>/dev/null || true
  compiled_key=$(json_str release_key_id "$WORK/doctor-staged.json")
  if [ "$compiled_key" != "$KEY_ID" ]; then
    rm -rf "$STAGE"
    STAGE=""
    die 20 "installer key $KEY_ID != compiled key '${compiled_key:-none}'; staged files removed" "$sig_repair"
  fi
  if [ "$PLAT_OS" = "macos" ]; then
    old_app="$HOME/Applications/.$BUNDLE_NAME.old-$$"
    rm -rf "$old_app"
    [ -d "$APP_PATH" ] && mv "$APP_PATH" "$old_app"
    mv "$STAGED_APP" "$APP_PATH"
    rm -rf "$old_app"
  else
    mkdir -p "$DATA_DIR/app"
    rm -rf "$APP_PATH"
    mv "$STAGE/$VERSION" "$APP_PATH"
    link_atomic "$VERSION" "$DATA_DIR/app/current"
  fi
  rm -rf "$STAGE"
  STAGE=""
fi
[ -x "$BIN" ] || die 15 "$BIN is not executable after layout" "chmod 0700 ~/.company-os-desktop"

link_atomic "$BIN" "$HOME/.local/bin/$BIN_NAME"
link_atomic "$BIN" "$HOME/.local/bin/$ALIAS_NAME"
if [ "$PLAT_OS" = "linux" ] && [ -f "$APP_PATH/$BIN_NAME.desktop" ]; then
  mkdir -p "$HOME/.local/share/applications"
  sed "s|^Exec=.*|Exec=$HOME/.local/bin/$BIN_NAME %U|" "$APP_PATH/$BIN_NAME.desktop" \
    | write_atomic "$HOME/.local/share/applications/$BIN_NAME.desktop"
  chmod 0644 "$HOME/.local/share/applications/$BIN_NAME.desktop"
  if have update-desktop-database; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
  fi
fi

policy_channel=$CHANNEL
[ -n "$FROM_BUNDLE" ] && policy_channel="manual"
if [ ! -f "$DATA_DIR/policy/local.json" ]; then
  printf '{"update":{"channel":"%s"}}\n' "$policy_channel" | write_atomic "$DATA_DIR/policy/local.json"
fi
printf '{"schema":"%s","version":"%s","channel":"%s","method":"%s","install_kind":"%s","installed_at":"%s","installer_sha256":"%s","signed":true,"release_key_id":"%s"}\n' \
  "$INSTALL_SCHEMA" "$VERSION" "$policy_channel" "$INSTALL_METHOD" "$INSTALL_KIND" "$(now_utc)" \
  "$(sha256_file "$0" 2>/dev/null || printf unknown)" "$KEY_ID" \
  | write_atomic "$DATA_DIR/install.json"
if [ "$SHELL_VERIFIED" -eq 1 ] && [ -n "$LOG_HEAD" ]; then
  printf '%s\n' "$LOG_HEAD" | write_atomic "$DATA_DIR/updates/seen-log-head"
fi
printf '{"at":"%s","version":"%s","channel":"%s","key_id":"%s","manifest_sha256":"%s"}\n' \
  "$(now_utc)" "$VERSION" "$CHANNEL" "$KEY_ID" "$MANIFEST_SHA256" >>"$DATA_DIR/updates/update-log.jsonl"
chmod 0600 "$DATA_DIR/updates/update-log.jsonl"

# ===========================================================================
# 8/9 daemon — the binary is the only unit writer
# ===========================================================================
if [ "$PLAT_OS" = "macos" ]; then
  DAEMON_LABEL=$LAUNCHD_LABEL
else
  DAEMON_LABEL="systemd --user $BIN_NAME"
fi
if [ "$NO_DAEMON" -eq 1 ]; then
  step 8 "daemon  skipped (--no-daemon)"
  DAEMON_STATE="not installed"
else
  step 8 "daemon"
  if [ "$ALREADY_INSTALLED" -eq 1 ]; then
    "$BIN" daemon install --if-changed >&2 || die 16 "daemon install --if-changed failed" "$ALIAS_NAME daemon install"
  else
    "$BIN" daemon install >&2 || die 16 "daemon install failed" "$ALIAS_NAME daemon install"
  fi
  if "$BIN" daemon status >/dev/null 2>&1; then DAEMON_STATE="running"; else DAEMON_STATE="installed"; fi
fi

# ===========================================================================
# 9/9 enroll + server + card
# ===========================================================================
step 9 "enroll + server"
COMPANY_LINE="local-personal · not enrolled"
if [ -n "$ORG" ] && [ "$NO_ENROLL" -eq 0 ]; then
  if [ -n "$FROM_BUNDLE" ]; then
    COMPANY_LINE="local-personal · enrollment pending (airgap; run: $ALIAS_NAME enroll --org $ORG …)"
  else
    enroll_repair="$ALIAS_NAME enroll --org $ORG --credential-file <path>"
    if [ "$TOKEN_STDIN" -eq 1 ]; then
      [ -n "$TOKEN_ARGV" ] && log "warning: --token ignored; using --token-stdin"
      "$BIN" enroll --org "$ORG" --token-stdin --api-base "$API_BASE" >&2 || die 17 "enrollment failed (install kept)" "$enroll_repair"
    elif [ -n "$CREDENTIAL_FILE" ]; then
      "$BIN" enroll --org "$ORG" --credential-file "$CREDENTIAL_FILE" --api-base "$API_BASE" >&2 || die 17 "enrollment failed (install kept)" "$enroll_repair"
    elif [ -n "$TOKEN_FILE" ]; then
      "$BIN" enroll --org "$ORG" --token-file "$TOKEN_FILE" --api-base "$API_BASE" >&2 || die 17 "enrollment failed (install kept)" "$enroll_repair"
    else
      "$BIN" enroll --org "$ORG" --token "$TOKEN_ARGV" --api-base "$API_BASE" >&2 || die 17 "enrollment failed (install kept)" "$enroll_repair"
    fi
    [ "$NO_DAEMON" -eq 1 ] || "$BIN" daemon restart >&2 || true
  fi
fi
if [ -f "$DATA_DIR/enrollment.json" ]; then
  managed_by=$(json_str company_display_name "$DATA_DIR/enrollment.json")
  device_id=$(json_str device_id "$DATA_DIR/enrollment.json")
  short_id=$device_id
  if [ ${#device_id} -gt 8 ]; then
    short_id="$(printf '%s' "$device_id" | cut -c1-4)…$(printf '%s' "$device_id" | sed 's/.*\(..\)$/\1/')"
  fi
  COMPANY_LINE="Managed by ${managed_by:-company} · device $short_id"
fi

# Server probe: GET http://127.0.0.1:3847/api/company/health (200 = attached).
# The stack is never installed from here; the card prints its one-liner.
health_code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "$API_BASE$API_HEALTH_PATH" 2>/dev/null || true)
if [ "$health_code" = "200" ]; then
  SERVER_LINE="attached $API_BASE"
  server_state="attached"
else
  SERVER_LINE="not found → $SERVER_INSTALL_CMD"
  server_state="not_found"
fi

"$BIN" doctor --json >"$WORK/doctor.json" 2>/dev/null || true
for check_id in install daemon engine; do
  st=$(sed -n 's/.*"id":"'"$check_id"'"[^}]*"status":"\([a-z_]*\)".*/\1/p' "$WORK/doctor.json" | head -n 1)
  case "$st" in
    ok | warn) ;;
    "") log "warning: doctor did not report the '$check_id' check" ;;
    *) log "warning: doctor reports $check_id: $st — run: $ALIAS_NAME doctor --fix" ;;
  esac
done

elapsed=$(( $(date +%s) - START_EPOCH ))
if [ "$PLAT_OS" = "macos" ]; then
  # shellcheck disable=SC2088  # printed, never opened
  app_col="~/Applications/$BUNDLE_NAME"
  next_line="open -a \"Company OS\"    ·    $ALIAS_NAME doctor"
else
  # shellcheck disable=SC2088  # printed, never opened
  app_col="~/.company-os-desktop/app/current"
  next_line="$ALIAS_NAME    ·    $ALIAS_NAME doctor"
fi

if [ "$JSON" -eq 1 ]; then
  printf '{"ok":true,"card":{"version":"%s","channel":"%s","key_id":"%s","elapsed_s":%s,"app":"%s","cli":"%s","daemon":{"state":"%s","label":"%s","log":"%s"},"company":"%s","server":{"state":"%s","api_base":"%s"},"next":"%s"}}\n' \
    "$VERSION" "$CHANNEL" "$KEY_ID" "$elapsed" "$(json_escape "$app_col")" "$ALIAS_NAME" \
    "$DAEMON_STATE" "$(json_escape "$DAEMON_LABEL")" "$(json_escape "$DATA_DIR/daemon.log")" \
    "$(json_escape "$COMPANY_LINE")" "$server_state" "$API_BASE" "$(json_escape "$next_line")"
  exit 0
fi

printf '✓ Company OS Desktop %s installed   channel %s · signed ok (key %s) · %ss\n' "$VERSION" "$CHANNEL" "$KEY_ID" "$elapsed"
printf '  App      %s       CLI  %s  (%s)\n' "$app_col" "$ALIAS_NAME" "$BIN_NAME"
printf '  Daemon   %s  %s   logs %s\n' "$DAEMON_STATE" "$DAEMON_LABEL" "$DATA_DIR/daemon.log"
printf '  Company  %s\n' "$COMPANY_LINE"
printf '  Server   %s\n' "$SERVER_LINE"
printf '  Next     %s\n' "$next_line"
exit 0
