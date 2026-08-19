#!/usr/bin/env bash
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "macOS warning contract skipped on non-Darwin host"
  exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LOG="$(mktemp /tmp/company-os-desktop-macos-warnings.XXXXXX)"
trap 'rm -f "$LOG"' EXIT

if ! (cd "$ROOT" && CARGO_TERM_COLOR=never RUSTC_WRAPPER= \
  cargo build -p company-os-desktop) \
  >"$LOG" 2>&1; then
  cat "$LOG" >&2
  exit 1
fi

for forbidden in \
  'unexpected `cfg` condition value: `cargo-clippy`' \
  'contain code that will be rejected by a future version of Rust'
do
  if grep -Fq -- "$forbidden" "$LOG"; then
    echo "macOS warning contract failed: found: $forbidden" >&2
    grep -F -- "$forbidden" "$LOG" >&2 || true
    exit 1
  fi
done

echo "macOS warning contract passed"
