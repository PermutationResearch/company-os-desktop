#!/usr/bin/env bash
# The edge serves exactly the canonical installer (contract §3): cmp must be
# silent, and the Worker must still import the file it serves.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash -n "$ROOT/scripts/sync-installer.sh"
cmp "$ROOT/install/install.sh" "$ROOT/edge/src/install.sh" \
  || { echo "edge/src/install.sh is not byte-identical to install/install.sh — run scripts/sync-installer.sh" >&2; exit 1; }
grep -Fq 'import installSh from "./install.sh";' "$ROOT/edge/src/index.ts" \
  || { echo "edge/src/index.ts no longer imports ./install.sh" >&2; exit 1; }
grep -Fq 'url.pathname === "/install.sh"' "$ROOT/edge/src/index.ts" \
  || { echo "edge/src/index.ts no longer serves /install.sh" >&2; exit 1; }
"$ROOT/scripts/sync-installer.sh" --check >/dev/null
echo "installer sync contract tests passed"
