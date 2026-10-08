# Company OS Desktop fork

## Canonical shell decision

The Zeron-based native GPUI application (`apps/zeron` → `company-os-desktop`,
rendered by `crates/ui`) is the sole customer shell. This reverses the
2026-08-28 GPUiX decision: the port under `apps/gpuix/` is abandoned (parent
repository ADR 0004, 2026-09-16), is excluded from every release claim and
capability ledger, and may be deleted without a further decision. It must not
share a renderer process with the shipped shell.

The reusable engine, Company OS projections, RPC, updater, and packaging assets
in this fork remain behind a typed process boundary. The current
unauthenticated loopback RPC is feasibility-only and blocks production release.

This repository is a local fork of `zeronsh/comet`, pinned to upstream commit
`b53a68e09270ac9248995c8dfc8d6e102936ff7a` (Comet/Zeron `0.2.1`, MIT).

Upstream: <https://github.com/zeronsh/comet>

## Authority boundary

- Company OS is authoritative for companies, principals, permissions, tasks,
  approvals, evidence, receipts, and terminal outcomes.
- The desktop's Loro/CRDT store is a viewport/session cache only.
- Company OS objects are projected through `company-os-viewport`; they are not
  written into the persistent Zeron `Space` or `Chat` schemas as business truth.
- ACP receives only a host-verified company, principal, and scopes. Bearer and
  principal tokens must remain in the authenticated host and must never be
  placed in ACP frames, process arguments, transcripts, or the local cache.
- Approval panels are display/re-entry surfaces. They do not manufacture an
  approval locally; signed authorization returns through Company OS.

## Preserved internal clients

The web Console and Ratatui client remain internal/operator surfaces. They are
not additional customer desktops or fallback update channels.

## Runtime wiring

The default harness is `company-os`. When the headed app opens, it also starts
or reuses the repository's canonical `scripts/company-os --no-open` launcher;
the app retains and gracefully stops that launcher only when it owns it.
`COMPANY_OS_DESKTOP_AUTOSTART=0` means an operator owns the Company OS service
lifecycle separately; it does not enable local provider execution. The default
picker entry and the explicit OpenRouter entry share the same governed route,
including scoped tools and run receipts. The lower-level
`scripts/company-os-acp` boundary remains available for standalone authenticated
ACP integrations, but is not a second desktop execution path.
Codex, Claude Code, Pi, and Oh My Pi are separate
picker choices. In the default lane each is admitted as its own Company OS
provider run (`Company OS → Codex`, `Company OS → OMP`, and so on), with
identity, policy, scoped tools, approvals, memory/context, and receipts kept
outside the provider runtime. The legacy `COMPANY_OS_DESKTOP_RUNTIME` variable
is ignored; no value can select direct execution in the customer desktop.

Provider selection is one harness runtime per turn. Pi and OMP may select an
explicit provider-qualified Codex or Claude subscription model, but that does
not launch a second ACP runtime inside them: the receipt records the Pi/OMP
harness plus the exact model identity. An implicit nested runtime remains
unsupported. The governed provider lane requires the installed
`company-os-provider-broker` (or `COMPANY_OS_PROVIDER_BROKER_EXECUTABLE`). This
fork ships the broker at `<HSMII_HOME>/scripts/company-os-provider-broker`; it
validates the server-issued provider/company/principal/scope/run grant, loads
only allowlisted provider credentials from the broker-owned environment, and
then execs the selected ACP adapter. A missing or invalid broker is shown as
unavailable rather than silently falling back to a direct CLI.

Standalone Claude Code and Codex choices follow the same rule. In the default
Company OS lane, their subscription credentials are brokered for the selected
run; the picker exposes a `Governed subagents` option that is **Off** by
default. Turning it on only grants the signed `company_os_delegate_subagent`
capability for that run. The provider's native `Task`/subagent action remains
refused: delegation must create a Company OS child task/run with its own scope,
policy, approvals, memory/context, and receipts.

The abandoned GPUiX shell included Outcome Radar as a first-class surface. It
renders the server-ranked, proposal-only `company_os.outcome_radar.v1` read
model; it does not rank locally or persist business state. Starting a
recommendation creates a canonical Company OS task, and dismissing it records a
Company OS decision receipt through the typed desktop RPC.

The GPUiX shell also carried a Trace Explorer; the Zeron shell's equivalent is
`crates/ui/src/company/traces.rs`. Its
flight-recorder table, span drill-down, and chat-shaped fleet questions call
the tenant-scoped Company OS trace-query API through typed local RPC. The Rust
engine retains the company credentials, verifies the returned company, schema,
and source, removes principal identity, and repeats the 200-row bound before
data reaches the renderer. `WatchCompanyTraces` keeps the same credentials in
the engine while relaying a bounded, company-verified SSE projection of active
runs and tool/model span lifecycle events. Completed history reconciles from
OpenSearch; prompts, reasoning, tool payloads, and credentials are never part
of the live event contract.

When the selected OMP model is `openai-codex/<model>`, the broker can bridge
the existing ChatGPT subscription login from `CODEX_HOME/auth.json` into a
short-lived, mode-0600 OMP agent store. It imports only the nested access,
refresh, account, and expiry fields, keeps the normal `~/.omp` profile free of
the copied OAuth row, removes `CODEX_HOME` before OMP starts, and deletes the
temporary store when the ACP child exits. OAuth values never enter ACP frames,
Company OS receipts, or the desktop transcript. If the local Codex login is
missing or malformed, OMP remains selectable but reports its normal provider
authentication error instead of falling back to an ungoverned runtime.

Pi exposes explicit OpenRouter-free, Codex-subscription, and
Claude-subscription model rows. Its broker creates a mode-0700 private HOME,
agent directory, session, launch directory, and MCP configuration for every
turn. Only the selected provider's short-lived access credential is written to
that temporary runtime; refresh tokens, unrelated Pi credentials, ambient MCP
configuration, and provider defaults are excluded. The admitted model is also
passed on Pi's command line, so a different default cannot silently run.

The production registry contains only Company OS and provider adapters that the
Company OS broker can admit. Cursor, Grok, Hermes, local OpenAI-compatible
servers, and any future harness remain unavailable in the customer desktop
until a governed broker adapter exists. Lower-level direct constructors may be
used by isolated crate tests, but are not registered or selectable by the app.

## Connecting to a company

What the desktop needs, all in one credentials home: `HSM_COMPANY_OS_AUTH_HOME`,
otherwise `~/.hsmii`. `HSMII_HOME` is the Company OS code root and is never
read for credentials. The desktop exports this home to the launcher and the
installer it starts, so they write the files where it reads them.

| File (mode 600) | Written by | Used for |
|---|---|---|
| `company-os-api.bearer` | `scripts/company-os-local-auth.sh` | transport bearer |
| `company-os-run-capability-signing.pub` | same | verifying signed run grants |
| `company-os-active-company.env` + `company-os-tenants/<id>.env` | console sign-in | selected company and the person's principal |
| `company-os-device-identity.json` (non-macOS) or the Keychain item `com.hsmii.company-os.device-identity` | console device enrolment | signing device exchanges |

- **Two principals.** The person's principal serves the human UI and is
  renewed with the device key (`principal-exchange`; macOS and Linux). Governed
  runs are admitted, receipted and settled under a desktop agent principal from
  `desktop-agent-exchange`. Company OS refuses run admission with a person's
  principal. That exchange needs an enrolled device of a company owner or
  administrator. The agent principal is held in memory only.
- **Failure messages.** A missing or misplaced file, an unenrolled device, a
  rejected or expired principal and a revoked device each have their own
  recovery card naming the cause. They are never reported as "Company OS is
  not responding". "Try again" re-checks; only "Restart Company OS" restarts
  anything.
- **Host identity.** No credential (bearer, principal, device proof) leaves
  the desktop until the API base passes two checks. It must be HTTPS, or HTTP
  to a loopback address. And it must sign a fresh nonce at
  `GET /api/company/host-proof` with the run-capability key whose verifying
  half the desktop holds (`company_os_run_capability::host_proof`). A
  verified host is remembered for 60 seconds. Credentialed clients never
  follow redirects. A Company OS server without the route fails the check
  ("did not prove its identity", HTTP 404), so it needs a server that
  carries it. The proof shows the host holds the key; it does not protect
  cleartext from an active relay, which is why remote bases must be HTTPS.
- **Blast radius (first slice).** No child process (agent harnesses, CLIs,
  git, terminals) inherits the Company OS bearer, principals, signing key or
  edge token (`zeron_harness::CREDENTIAL_ENV`). The device relay refuses
  every Company OS method, terminals and project actions
  (`zeron_engine::relay_policy`); those work only from this computer.
  Still open:
  - The bearer and principals are plain mode-600 files, not OS-keychain items.
  - The loopback RPC token is a file any same-user process can read. A local
    agent could therefore answer its own permission prompt or call Company OS
    methods through the IPC socket. Fixing that needs a UI-held capability
    separate from that token; a UI attached to a daemon is an IPC client today.
  - Permission answers still cross the relay from the person's other devices.
  - Agents are not sandboxed.
- **Console address.** The console that recovery actions open comes from
  `HSM_COMPANY_CONSOLE_URL` or `COMPANY_OS_CONSOLE_URL`, then
  `COMPANY_OS_CONSOLE_PORT`, then `http://127.0.0.1:3050`.
- **Known gap.** The packaged Docker install does not yet write the bearer or
  verifying key to the credentials home, and configures no run-capability
  signing key. Device enrolment outside macOS is development-only. Treat the
  packaged path as unable to connect until that is fixed and proven.

Provider handoff configuration for standalone ACP use:

```text
HSM_ACP_PROVIDER_BASE_URL=http://127.0.0.1:8080/v1
HSM_ACP_MODEL=<provider-model>
HSM_ACP_API_KEY_ENV=<name-of-provider-key-env>   # optional
```

The desktop sets the `HSM_ACP_VERIFIED_*` values itself, from the verified
company, principal and scope, for the processes it starts. They are ephemeral
authenticated-host handoff values, intentionally excluded from launchd/systemd
persistence.

Company OS ACP extensions use `company_os.viewport_event.v1` and map to the
existing native transcript/diff components:

- trace → sanitized live work trace
- tool start/result → action and receipt cards
- approval → authorization panel with no local approve action
- evidence → evidence receipt card
- proposed diff → existing diff pane
- ACP cancel → governed cancellation
- queued ACP prompt → governed follow-up at the next turn boundary

## AgentChat intake contract

The desktop engine also exposes the Company OS two-primitive AgentChat
contract through its authenticated Company OS surface:

- `EnqueueCompanyChat` appends a typed `user`, `tool`, `webhook`, `timer`, or
  `context` input and never starts a model turn. On the first call, omit
  `threadId`; Company OS creates the durable thread and returns its UUID.
- `ObtainCompanyChat` takes that returned Company OS `threadId` and runs one
  governed response over the pending inputs.

The returned Company OS thread UUID is the continuity key; a legacy local cache
chat ID must not be guessed as a Company OS thread ID. The desktop RPC forwards
authentication in the engine only and returns no bearer, principal token, or
host model binding to the renderer. The existing ACP `session/prompt` stream
remains the native provider-runtime path until a streaming AgentChat projection
is added; these methods are the durable intake/obtain seam beside that path,
not a second local authority.

## Dogfooding contract

Using Company OS Desktop ourselves counts as dogfooding only when the resulting
work has a Company OS run identity and durable receipt. A local Codex, Claude,
or other harness session outside this boundary is useful development work, but
it is not evidence that Company OS operated the company.

Every dogfood receipt must identify the company, principal, admitted task/run,
policy or capability grant, selected harness, exact model, governed actions,
evidence, and terminal outcome. Harness and model can change between runs; the
Company OS authority and receipt contract cannot.

## Desktop identity

- binary: `company-os-desktop`
- macOS bundle: `Company OS.app`
- bundle id: `com.hsmii.companyos.desktop`
- data directory: `~/.company-os-desktop`
- Rust toolchain: pinned `1.97.0` (required by the pinned GPUI dependency)
- upstream Comet commit: `b53a68e09270ac9248995c8dfc8d6e102936ff7a`

The fork starts local/cache-only and does not connect to Zeron's production
edge or WorkOS tenant. A fork-owned cache-sync edge is explicit configuration;
publishing is likewise gated on fork-owned release-bucket secrets.

## Remote status

The local fork is complete and pinned. A GitHub fork remote has not been
created because the available `gh` credentials are invalid; `upstream` remains
the read-only source remote.
