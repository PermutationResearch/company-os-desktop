# Native IPC catalog diagnostic

Use `catalog_readiness.py` on macOS or Linux to measure the running engine's authenticated IPC readiness and each selected harness's catalog response. It requires Python 3.10 or newer and `websockets>=14` in the invoking Python environment.

Run from the desktop checkout and name the harnesses required for the selected composition:

```sh
python3 scripts/catalog_readiness.py \
  --required company-os --required codex --required claude-code \
  --optional hermes --optional pi \
  --readiness-timeout 30 --catalog-timeout 25
```

The default IPC URL is `ws://127.0.0.1:27654`. `--url` can select another loopback port. `--token-file` defaults to `~/.company-os-desktop/rpc-token`; use the token file for the same engine/data directory as that port. The file must be private and owned by the invoking user. Token values and raw upstream error messages are omitted from the JSON report.

The diagnostic waits for an explicit `EngineReady` response, reads `ListHarnesses`, then runs independent `ListModels` calls with per-harness deadlines. A missing or failed optional adapter remains a separate result; it cannot discard required-lane results. Timed-out calls send the public RPC cancellation frame. Exit status is zero only when every named required harness returns a valid nonempty catalog. `--required` may be repeated for Company OS, OpenRouter, Codex, Claude Code, OMP, or another harness actually enabled on the device.

The report proves IPC and catalog responses within the requested deadlines. A catalog may come from the engine's cache or static fallback, so this does not establish provider identity, quota, or a successful reply. The probe sends no chat prompts and performs no engine launch, restart, installation, or Rust compilation. The existing `company-os-provider-readiness.mjs` checks the separate selected Codex account/catalog/quota surface.

Fixture verification uses authenticated loopback WebSocket servers, including delayed readiness, missing Hermes, optional resolution refusal, a hanging required catalog, and the invoked CLI:

```sh
PYTHONPATH=scripts python3 -m unittest -v test_catalog_readiness
```
