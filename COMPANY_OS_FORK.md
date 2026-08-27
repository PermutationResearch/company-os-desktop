# Company OS Desktop fork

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

## Preserved clients

This fork is an additional native viewport. It does not replace the Company OS
web console or HSM-II's Ratatui client used over SSH and on low-resource hosts.

## Runtime wiring

The default harness is `company-os`. When the headed app opens, it also starts
or reuses the repository's canonical `scripts/company-os --no-open` launcher;
the app retains and gracefully stops that launcher only when it owns it.
Set `COMPANY_OS_DESKTOP_AUTOSTART=0` for an explicit local-only launch. It launches HSM-II's
Company OS provider broker with the Zeron-selected `stealth/ox-alpha` model.
The default picker entry and the explicit `OpenRouter (Company OS)` entry share
this exact governed route, including scoped MCP tools and run receipts. The
lower-level `scripts/company-os-acp` boundary remains available for standalone
authenticated ACP integrations, but is not a second desktop execution path.
Codex, Claude Code, Pi, and Oh My Pi are separate
picker choices. In the default lane each is admitted as its own Company OS
provider run (`Company OS → Codex`, `Company OS → OMP`, and so on), with
identity, policy, scoped tools, approvals, memory/context, and receipts kept
outside the provider runtime. `COMPANY_OS_DESKTOP_RUNTIME=direct` is the
explicit local/development escape hatch and is not Company OS business truth.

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

In `COMPANY_OS_DESKTOP_RUNTIME=direct`, the picker also supports two explicit,
text-only OpenAI-compatible adapters. These are development lanes, not the
default governed OpenRouter row:

- `OpenRouter` reads `OPENROUTER_API_KEY` (or the Zeron-prefixed equivalent),
  discovers `/v1/models`, and only offers models with a `:free` id or zero
  prompt/completion pricing.
- `Local models` reads `ZERON_LOCAL_BASE_URL`, `LM_STUDIO_BASE_URL`,
  `OPENAI_BASE_URL`, or `OLLAMA_HOST`, then discovers `/v1/models`. Set
  `ZERON_LOCAL_MODEL` when a headless run needs a fixed model without opening
  the picker.

Provider keys and endpoint values are read from the launch environment only;
they are not persisted in desktop preferences, transcripts, receipts, or
Company OS ACP frames. The direct adapters do not expose tools or receive
Company OS business context. To use an OpenRouter credential, set it in the
process environment (and rotate it after sharing it in chat):

```sh
export OPENROUTER_API_KEY='...'
export ZERON_OPENROUTER_MODEL='provider/model:free' # optional
```

The first launch with these variables auto-enables the corresponding provider;
after the user edits Settings → Agents, the persisted enablement set is
authoritative. `COMPANY_OS_DESKTOP_HARNESS=open-router` (or `local`) selects a
provider for headless/default sessions, while the governed Company OS harness
remains the default when no explicit selection is made.

Required host configuration:

```text
HSMII_HOME=/path/to/hyper-stigmergic-morphogenesisII
HSM_ACP_PROVIDER_BASE_URL=http://127.0.0.1:8080/v1
HSM_ACP_MODEL=<provider-model>
HSM_ACP_API_KEY_ENV=<name-of-provider-key-env>   # optional
HSM_ACP_VERIFIED_COMPANY_ID=<verified-company-id>
HSM_ACP_VERIFIED_PRINCIPAL=<verified-principal>
HSM_ACP_VERIFIED_SCOPES=company_os:tasks
```

The `HSM_ACP_VERIFIED_*` values are ephemeral authenticated-host handoff
values. They are intentionally excluded from launchd/systemd persistence.

Company OS ACP extensions use `company_os.viewport_event.v1` and map to the
existing native transcript/diff components:

- trace → sanitized live work trace
- tool start/result → action and receipt cards
- approval → authorization panel with no local approve action
- evidence → evidence receipt card
- proposed diff → existing diff pane
- ACP cancel → governed cancellation
- queued ACP prompt → governed follow-up at the next turn boundary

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
