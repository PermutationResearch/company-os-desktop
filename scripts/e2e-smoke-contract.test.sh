#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SMOKE="$ROOT/scripts/e2e-smoke.sh"
DEMO="$ROOT/scripts/dev-demo.sh"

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
    echo "stale contract text in ${file#$ROOT/}: $stale" >&2
    exit 1
  fi
}

bash -n "$SMOKE"
bash -n "$DEMO"

require_text "$SMOKE" 'npm --prefix "$ROOT/edge" ls --depth=0'
require_text "$SMOKE" 'npx --no-install wrangler dev'
require_text "$SMOKE" 'kill -0 "$watched_pid"'
require_text "$SMOKE" 'cargo metadata --no-deps --format-version 1'
require_text "$SMOKE" 'cargo build -q -p company-os-desktop'
require_text "$SMOKE" 'COMPANY_OS_DESKTOP="$TARGET_DIR/debug/company-os-desktop"'
require_text "$SMOKE" 'DRIVER="$TARGET_DIR/debug/examples/e2e_driver"'
require_text "$SMOKE" 'wait_for "edge /health" 90 "$EDGE_PID"'
require_text "$SMOKE" 'wait_for "engine A ipc :$A_PORT" 60 "$A_PID"'
require_text "$SMOKE" 'wait_for "engine B ipc :$B_PORT" 60 "$B_PID"'
reject_text "$SMOKE" 'cargo build -q -p zeron)'
reject_text "$SMOKE" 'target/debug/zeron"'

require_text "$DEMO" 'cargo build -p company-os-desktop'
require_text "$DEMO" 'cargo metadata --no-deps --format-version 1'
require_text "$DEMO" 'COMPANY_OS_DESKTOP="$TARGET_DIR/debug/company-os-desktop"'
reject_text "$DEMO" 'cargo build -p zeron '
reject_text "$DEMO" './target/debug/zeron '

echo "e2e smoke contract tests passed"
