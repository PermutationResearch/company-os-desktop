#!/usr/bin/env bash
# Copy the canonical installer to the edge Worker (contract §3): install/install.sh
# is the source of truth; edge/src/install.sh is what `curl …/install.sh` serves
# and must be byte-identical. scripts/installer-sync-contract.test.sh enforces it.
#
# Usage: scripts/sync-installer.sh [--check]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="$ROOT/install/install.sh"
DST="$ROOT/edge/src/install.sh"

if [[ "${1:-}" == "--check" ]]; then
  if cmp -s "$SRC" "$DST"; then
    echo "edge/src/install.sh is in sync"
    exit 0
  fi
  echo "edge/src/install.sh is out of sync with install/install.sh — run scripts/sync-installer.sh" >&2
  exit 1
fi
cp "$SRC" "$DST"
chmod 0644 "$DST"
echo "synced install/install.sh -> edge/src/install.sh ($(wc -c <"$SRC" | tr -d ' ') bytes)"
