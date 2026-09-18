#!/usr/bin/env bash
# Regenerate tests/fixtures/release/{manifest.json,manifest.json.sig,release-log.jsonl}
# signed with the DEVELOPMENT ONLY release key (key_id 789aeac8; see
# crates/update/src/signing.rs). The private half never lives in the repo:
# point COS_RELEASE_DEV_KEY at its PKCS#8 PEM. Requires OpenSSL 3 (macOS system
# openssl is LibreSSL and cannot do Ed25519) and python3.
#
# Usage: COS_RELEASE_DEV_KEY=/path/to/cos-release-dev.key scripts/make-release-fixtures.sh
#
# The manifest is published "now" and expires 30 days later, the ceiling the
# verifier enforces; crates/update tests pin their clock from the fixture, so
# regenerating is safe at any time. The release log is three chained lines
# (0.2.4, 0.2.5, 0.3.0); the last names the manifest's sha256.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/tests/fixtures/release"
OPENSSL="${OPENSSL:-/opt/homebrew/opt/openssl@3/bin/openssl}"
KEY="${COS_RELEASE_DEV_KEY:-}"
EXPECTED_KEY_ID="789aeac8"

if [[ -z "$KEY" || ! -r "$KEY" ]]; then
  echo "make-release-fixtures: set COS_RELEASE_DEV_KEY to the development signing key (PKCS#8 PEM)" >&2
  exit 2
fi
if ! "$OPENSSL" version 2>/dev/null | grep -q '^OpenSSL 3'; then
  echo "make-release-fixtures: $OPENSSL is not OpenSSL 3 (set OPENSSL=)" >&2
  exit 2
fi

# The key must be the pinned development key: derive its key_id (first 8 hex
# of sha256 over the raw 32-byte public key, the last 32 bytes of the SPKI DER).
actual_key_id="$("$OPENSSL" pkey -in "$KEY" -pubout -outform DER 2>/dev/null | tail -c 32 | "$OPENSSL" dgst -sha256 -r | cut -c1-8)"
if [[ "$actual_key_id" != "$EXPECTED_KEY_ID" ]]; then
  echo "make-release-fixtures: key id $actual_key_id is not the pinned development key $EXPECTED_KEY_ID" >&2
  exit 3
fi

mkdir -p "$OUT"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# sign_b64 <file> → base64 raw Ed25519 signature over the file's bytes
sign_b64() {
  "$OPENSSL" pkeyutl -sign -inkey "$KEY" -rawin -in "$1" -out "$work/sig.bin"
  base64 < "$work/sig.bin" | tr -d '\n'
}

now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
expires="$(python3 - "$now" <<'EOF'
import sys, datetime
t = datetime.datetime.strptime(sys.argv[1], "%Y-%m-%dT%H:%M:%SZ") + datetime.timedelta(days=30)
print(t.strftime("%Y-%m-%dT%H:%M:%SZ"))
EOF
)"

python3 - "$OUT/manifest.json" "$now" "$expires" "$EXPECTED_KEY_ID" <<'EOF'
import json, sys, hashlib
out, now, expires, key_id = sys.argv[1:5]
manifest = {
    "schema": "company-os-desktop.release-manifest.v2",
    "version": "0.3.0",
    "channel": "stable",
    "published_at": now,
    "expires_at": expires,
    "required_version_min": "0.2.4",
    "key_id": key_id,
    "files": {
        "company-os-desktop-0.3.0-linux-x86_64.tar.gz": {
            "sha256": hashlib.sha256(b"fixture linux-x86_64 0.3.0").hexdigest(),
            "size": 48211234,
        },
        "company-os-desktop-0.3.0-macos-arm64-app.tar.gz": {
            "sha256": hashlib.sha256(b"fixture macos-arm64-app 0.3.0").hexdigest(),
            "size": 61233120,
        },
    },
}
with open(out, "w") as f:
    json.dump(manifest, f, indent=2, sort_keys=True)
    f.write("\n")
EOF
sign_b64 "$OUT/manifest.json" > "$OUT/manifest.json.sig"
echo >> "$OUT/manifest.json.sig"

# Release log: the producer's fixed member order {seq, version, channel,
# manifest_sha256, prev, published_at}, no whitespace; `sig` signs exactly those
# body bytes and is spliced in as the last member (the same construction as
# scripts/sign-release.sh; crates/update/src/release_log.rs::signed_bytes
# verifies the line without re-serialising it). `prev` is the sha256 of the
# previous line exactly as written.
manifest_sha="$("$OPENSSL" dgst -sha256 -r "$OUT/manifest.json" | cut -d' ' -f1)"
: > "$OUT/release-log.jsonl"
prev=""
seq=1
for entry in "0.2.4|$(printf 'fixture manifest 0.2.4' | "$OPENSSL" dgst -sha256 -r | cut -d' ' -f1)|2026-08-01T12:00:00Z" \
             "0.2.5|$(printf 'fixture manifest 0.2.5' | "$OPENSSL" dgst -sha256 -r | cut -d' ' -f1)|2026-08-20T12:00:00Z" \
             "0.3.0|$manifest_sha|$now"; do
  IFS='|' read -r version sha published <<< "$entry"
  python3 - "$seq" "$version" "$sha" "$prev" "$published" > "$work/body.json" <<'EOF'
import json, sys
seq, version, sha, prev, published = sys.argv[1:6]
obj = {"seq": int(seq), "version": version, "channel": "stable",
       "manifest_sha256": sha, "prev": prev, "published_at": published}
sys.stdout.write(json.dumps(obj, separators=(",", ":"), ensure_ascii=False))
EOF
  sig="$(sign_b64 "$work/body.json")"
  body="$(cat "$work/body.json")"
  line="${body%\}},\"sig\":\"${sig}\"}"
  printf '%s\n' "$line" >> "$OUT/release-log.jsonl"
  prev="$(printf '%s' "$line" | "$OPENSSL" dgst -sha256 -r | cut -d' ' -f1)"
  seq=$((seq + 1))
done

echo "wrote $OUT/manifest.json (+.sig) and release-log.jsonl; head=$prev"
