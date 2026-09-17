#!/usr/bin/env bash
# Run every installer test. Signature-dependent files skip loudly unless
# COMPANY_OS_TEST_RELEASE_KEY points at the development Ed25519 private key
# (kept outside the repo) and an OpenSSL >= 1.1.1 is reachable.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
status=0
for t in "$HERE"/*.test.sh; do
  echo "=== $(basename "$t")"
  if ! bash "$t"; then status=1; echo "FAILED: $(basename "$t")" >&2; fi
done
exit $status
