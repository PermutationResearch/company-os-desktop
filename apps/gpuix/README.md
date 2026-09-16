# Company OS GPUiX shell (abandoned)

> **Not the Company OS Desktop.** The Company OS Desktop is the native
> `company-os-desktop` application built from `apps/zeron`. This GPUiX port was
> abandoned on 2026-09-16 (parent repository ADR 0004); it is not a product
> surface, is excluded from every release claim, and may be removed.

This was a customer-shell migration experiment for Company OS. It uses
[`@gpuix/react`](https://github.com/remorses/gpuix) to render React/TypeScript
directly through GPUI. It does not use Electron, a browser DOM, or a WebView.

The shell is intentionally thin: Company OS authority remains in PostgreSQL and
`hsm_console`; the existing desktop engine owns bounded projections and typed
RPC. GPUiX renders those projections and sends typed actions. It must never
reimplement task admission, identity, model adoption, or ledger policy.

The native **Trace explorer** uses that same boundary for a tenant-scoped
flight recorder, expandable span sequences, and plain-language/PPL fleet
questions. Running spans arrive through `WatchCompanyTraces`, a typed local RPC
subscription backed by the authenticated Company OS SSE stream. Completed
history reconciles from OpenSearch every thirty seconds. The stream carries
only bounded span metadata; prompts, reasoning, tool inputs/results, and
credentials never enter GPUiX.

Development requires Bun. A customer build is produced with `bun build
--compile`, so the installed app does not require Bun, Node, TypeScript, Rust,
or a repository checkout.

```bash
bun install
bun run typecheck
bun test
bun run dev
```

By default the feasibility shell connects to the existing headless engine at
`ws://127.0.0.1:27654`. Override it for an isolated smoke with
`COMPANY_OS_DESKTOP_IPC_URL`.

With a headless engine running, verify the real typed RPC path with:

```bash
COMPANY_OS_DESKTOP_IPC_URL=ws://127.0.0.1:27654 bun run smoke:live
```

The current engine RPC is loopback-only but unauthenticated. That is acceptable
only for the feasibility slice; authenticated device-bound transport is a
blocking production gate in the self-serve release plan.

## Account connectors

Connectors opens a searchable account catalog. Choose an app, read its access
summary, and press **Connect to Company OS**. The engine prepares a provider approval
URL, the system browser opens it, and the desktop follows the native sign-in
session until Company OS saves the account. Polling stays mounted when switching
desktop surfaces. Returning to the app reloads saved accounts from Company OS;
the UI holds no access or refresh tokens. Custom MCP and Executor setup remain
in **Custom MCP & advanced**.

`ReadCompanyConnectorSignInSetup` checks installation availability without
starting OAuth. Missing registration disables Connect and places operator
configuration names behind Administrator details. Saved sign-in and verified
service access are displayed separately. Provider registration, vault setup,
and the deployed API's supported catalog still determine which apps work.

Verification from this directory:

```bash
bun run typecheck
bun run test
bun run build
bun run smoke:live
bun run src/connectors/readiness-smoke.ts
bun run src/connectors/accounts.native-smoke.tsx /tmp/company-os-connectors.png
```

The native fixture uses simulated provider responses to check keyboard entry,
missing provider setup, browser handoff, account refresh after consent, and
rehydration without starting OAuth again. Its screenshot is fixture data, not
proof of a real account connection. Native rendering and loopback probes need
macOS permissions unavailable inside a restricted filesystem sandbox.

On September 7, 2026, the live read-only probe returned zero saved accounts;
Gmail and Google Ads were the only first-party account entries and both
reported `setup_required`. The newer source catalog has more provider adapters,
but this UI build does not deploy them or configure OAuth registrations. No
provider consent or refresh was performed by these checks, and the running
installed application was not replaced.
