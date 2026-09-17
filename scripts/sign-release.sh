#!/usr/bin/env bash
# Release signing producer (contract §4.5). CI only in practice; the installer
# tests use it to build real signed fixtures with the development key.
#
#   COMPANY_OS_RELEASE_SIGNING_KEY=<path to Ed25519 PEM private key> \
#   scripts/sign-release.sh <channel> <version> [--dist <dir>] [--out <dir>]
#                           [--release-log <existing.jsonl>] [--published-at <ts>]
#                           [--expires-at <ts>] [--required-version-min <v>]
#
# Reads the built artifacts in --dist (default: dist/), writes into --out
# (default: releases/):
#   <channel>/manifest.json + .sig          v2 manifest, raw Ed25519 signature (base64)
#   manifests/<version>.json + .sig         the same bytes, addressable by version
#   manifest.json + .sig                    stable alias kept for the overlap release
#   release-log.jsonl                       the existing log plus one appended line
#   SHA256SUMS + .sig                       sha256 of every artifact
# Uploading is the workflow's job (.github/workflows/release.yml), so this
# script has no network access and no cloud credentials.
#
# Release-log line: {"seq","version","channel","manifest_sha256","prev",
# "published_at","sig"} where `prev` is sha256 of the previous full line
# (empty for the first line), and `sig` signs the line's bytes without the
# trailing `,"sig":"…"` member. crates/update/src/release_log.rs and
# install/install.sh verify exactly this shape.
#
# The private key never touches the repo: it is read from the path in
# COMPANY_OS_RELEASE_SIGNING_KEY only. OpenSSL >= 1.1.1 is required (Ed25519
# -rawin); macOS system LibreSSL cannot sign, set OPENSSL to a brew openssl@3.
set -euo pipefail

usage() { sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'; }

[[ $# -ge 2 ]] || { usage >&2; exit 2; }
CHANNEL="$1"; VERSION="$2"; shift 2
case "$CHANNEL" in stable|beta) ;; *) echo "sign-release: channel must be stable or beta" >&2; exit 2 ;; esac

DIST="dist"
OUT="releases"
EXISTING_LOG=""
PUBLISHED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
EXPIRES_AT=""
REQUIRED_MIN=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dist) DIST="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --release-log) EXISTING_LOG="$2"; shift 2 ;;
    --published-at) PUBLISHED_AT="$2"; shift 2 ;;
    --expires-at) EXPIRES_AT="$2"; shift 2 ;;
    --required-version-min) REQUIRED_MIN="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "sign-release: unknown flag $1" >&2; exit 2 ;;
  esac
done

KEY="${COMPANY_OS_RELEASE_SIGNING_KEY:-}"
[[ -n "$KEY" && -r "$KEY" ]] || { echo "sign-release: COMPANY_OS_RELEASE_SIGNING_KEY must name a readable private key file" >&2; exit 2; }
OPENSSL="${OPENSSL:-openssl}"
"$OPENSSL" pkeyutl -help 2>&1 | grep -q -- '-rawin' \
  || { echo "sign-release: $OPENSSL lacks Ed25519 -rawin (need OpenSSL >= 1.1.1; on macOS set OPENSSL=/opt/homebrew/opt/openssl@3/bin/openssl)" >&2; exit 2; }
command -v jq >/dev/null 2>&1 || { echo "sign-release: jq is required" >&2; exit 2; }
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }
sha256_str() { if command -v sha256sum >/dev/null 2>&1; then printf '%s' "$1" | sha256sum | cut -d' ' -f1; else printf '%s' "$1" | shasum -a 256 | cut -d' ' -f1; fi; }

# Detached raw Ed25519 signature over a file, base64 on one line.
sign_file() { # sign_file <file> <sigfile>
  local raw
  raw="$(mktemp)"
  "$OPENSSL" pkeyutl -sign -inkey "$KEY" -rawin -in "$1" -out "$raw"
  "$OPENSSL" base64 -A -in "$raw" >"$2"
  printf '\n' >>"$2"
  rm -f "$raw"
}

# key_id = first 8 hex of sha256(raw public key). The raw key is the last
# 32 bytes of the SubjectPublicKeyInfo DER (12-byte prefix).
pub_der="$(mktemp)"
"$OPENSSL" pkey -in "$KEY" -pubout -outform DER -out "$pub_der"
[[ "$(wc -c <"$pub_der" | tr -d ' ')" == "44" ]] || { echo "sign-release: key is not Ed25519" >&2; exit 2; }
KEY_ID="$(tail -c 32 "$pub_der" | { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; } | cut -c1-8)"
rm -f "$pub_der"

if [[ -z "$EXPIRES_AT" ]]; then
  # 30 days after published_at (contract §4.1 caps expires_at at +30 d).
  if date -u -d "$PUBLISHED_AT +30 days" +%Y-%m-%dT%H:%M:%SZ >/dev/null 2>&1; then
    EXPIRES_AT="$(date -u -d "$PUBLISHED_AT +30 days" +%Y-%m-%dT%H:%M:%SZ)"
  else
    EXPIRES_AT="$(date -u -j -v+30d -f %Y-%m-%dT%H:%M:%SZ "$PUBLISHED_AT" +%Y-%m-%dT%H:%M:%SZ)"
  fi
fi

shopt -s nullglob
artifacts=("$DIST"/company-os-desktop-"$VERSION"-*.tar.gz)
[[ ${#artifacts[@]} -gt 0 ]] || { echo "sign-release: no company-os-desktop-$VERSION-*.tar.gz under $DIST" >&2; exit 2; }

mkdir -p "$OUT/$CHANNEL" "$OUT/manifests"

# --- manifest v2 -------------------------------------------------------------
manifest="$(jq -cn --arg version "$VERSION" --arg channel "$CHANNEL" \
  --arg published_at "$PUBLISHED_AT" --arg expires_at "$EXPIRES_AT" --arg key_id "$KEY_ID" \
  '{schema:"company-os-desktop.release-manifest.v2", version:$version, channel:$channel,
    published_at:$published_at, expires_at:$expires_at, key_id:$key_id, files:{}}')"
if [[ -n "$REQUIRED_MIN" ]]; then
  manifest="$(jq -c --arg m "$REQUIRED_MIN" '.required_version_min = $m' <<<"$manifest")"
fi
: >"$OUT/SHA256SUMS"
for f in "${artifacts[@]}"; do
  name="$(basename "$f")"
  sha="$(sha256 "$f")"
  size="$(wc -c <"$f" | tr -d ' ')"
  manifest="$(jq -c --arg n "$name" --arg s "$sha" --argjson z "$size" '.files[$n] = {sha256:$s, size:$z}' <<<"$manifest")"
  printf '%s  %s\n' "$sha" "$name" >>"$OUT/SHA256SUMS"
done
# Signed bytes are served verbatim: write once, copy byte-for-byte.
printf '%s' "$manifest" >"$OUT/$CHANNEL/manifest.json"
sign_file "$OUT/$CHANNEL/manifest.json" "$OUT/$CHANNEL/manifest.json.sig"
cp "$OUT/$CHANNEL/manifest.json" "$OUT/manifests/$VERSION.json"
cp "$OUT/$CHANNEL/manifest.json.sig" "$OUT/manifests/$VERSION.json.sig"
if [[ "$CHANNEL" == "stable" ]]; then
  cp "$OUT/$CHANNEL/manifest.json" "$OUT/manifest.json"
  cp "$OUT/$CHANNEL/manifest.json.sig" "$OUT/manifest.json.sig"
fi
sign_file "$OUT/SHA256SUMS" "$OUT/SHA256SUMS.sig"
MANIFEST_SHA256="$(sha256 "$OUT/$CHANNEL/manifest.json")"

# --- release log -------------------------------------------------------------
log_out="$OUT/release-log.jsonl"
prev=""
seq=1
if [[ -n "$EXISTING_LOG" && -s "$EXISTING_LOG" ]]; then
  last="$(tail -n 1 "$EXISTING_LOG")"
  prev="$(sha256_str "$last")"
  seq=$(( $(jq -r '.seq' <<<"$last") + 1 ))
  if [[ "$EXISTING_LOG" != "$log_out" ]]; then cp "$EXISTING_LOG" "$log_out"; fi
elif [[ -z "$EXISTING_LOG" && -s "$log_out" ]]; then
  last="$(tail -n 1 "$log_out")"
  prev="$(sha256_str "$last")"
  seq=$(( $(jq -r '.seq' <<<"$last") + 1 ))
else
  : >"$log_out"
fi
body="$(jq -cn --argjson seq "$seq" --arg version "$VERSION" --arg channel "$CHANNEL" \
  --arg manifest_sha256 "$MANIFEST_SHA256" --arg prev "$prev" --arg published_at "$PUBLISHED_AT" \
  '{seq:$seq, version:$version, channel:$channel, manifest_sha256:$manifest_sha256, prev:$prev, published_at:$published_at}')"
body_file="$(mktemp)"; sig_file="$(mktemp)"
printf '%s' "$body" >"$body_file"
sign_file "$body_file" "$sig_file"
line="${body%\}},\"sig\":\"$(tr -d '\n' <"$sig_file")\"}"
rm -f "$body_file" "$sig_file"
printf '%s\n' "$line" >>"$log_out"

echo "signed $CHANNEL $VERSION with key $KEY_ID"
echo "  $OUT/$CHANNEL/manifest.json(.sig)  $OUT/manifests/$VERSION.json(.sig)  $OUT/SHA256SUMS(.sig)"
echo "  $log_out (seq $seq, head $(sha256_str "$line"))"
