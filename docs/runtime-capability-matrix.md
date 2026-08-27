# Desktop runtime capability matrix

The desktop treats Company OS as the invariant governance layer, Pi/OMP as
interchangeable harnesses, and OpenRouter/Codex/Claude as independently
selectable model sources. A model source is never a second authority.

| Harness | OpenRouter free | Codex subscription | Claude subscription |
| --- | --- | --- | --- |
| Pi | Governed | Governed | Governed |
| OMP | Governed | Governed | Governed |

Every cell keeps the same Company OS context, admission, scoped MCP surface,
approval policy, observability, and exact receipt contract. The immutable
composition identity is `harness + provider-qualified model`; neither axis is
inferred from a display label or an adapter default.

| Selection | Supported | Governance boundary | Notes |
| --- | --- | --- | --- |
| Company OS policy → OpenRouter / Ox Alpha | Yes | Company OS provider broker | The default policy row remains Ox Alpha; admission, scoped MCP calls, turn receipts, and terminal settlement share one run. |
| Company OS → OpenRouter free model | Yes | Company OS provider broker | The picker discovers OpenRouter's public zero-price/`:free` catalog, but execution still uses the governed `hsm_acp` broker rather than the direct text-only adapter. |
| Company OS → Codex subscription | Yes, locally authenticated | Company OS provider broker | The selected Codex model must be advertised and accepted exactly; receipts settle on the same Company OS run. |
| Company OS → OMP → OpenRouter, Codex, or Claude | Yes | Company OS provider broker | OMP is the harness; the provider-qualified model records which source powers the turn without creating a second ACP runtime. |
| Company OS → Claude Code | Yes | Company OS provider broker | Same governed MCP/receipt contract as Codex and OMP; current live availability still depends on an active Claude Code login. |
| Company OS → Pi → OpenRouter, Codex, or Claude | Yes | Company OS provider broker | Pi runs in an isolated home with one exact provider-qualified model and only that provider's access credential. The OpenRouter/Ox Alpha lane is live-proven by run `774a4bc2-3f1d-46e0-99c4-be17f0cd5f30`; Codex/Claude subscription rows fail closed when their local login is unavailable. |
| Direct Codex | Yes, explicit | Local/development only | Select only with `COMPANY_OS_DESKTOP_RUNTIME=direct`; not Company OS business truth. |
| Direct OMP | Yes, explicit | Local/development only | Same direct-lane limitation. |
| Second ACP runtime nested inside Pi/OMP | No | — | Pi/OMP may select provider-qualified subscription models, but they do not launch another Codex or Claude ACP runtime inside themselves. |

The picker crosses one model-catalog seam. It retains every discovered free
OpenRouter row. Pi subscription rows match the supported Pi 0.70.2 built-in
registry exactly (10 `openai-codex` and 23 `anthropic` models). OMP reads all
authoritative Codex/Claude rows from its existing model cache without a refresh
or network call; curated rows are fallback only when that provider has no cache
entry. Catalog-size limits must be handled by search/grouping in the UI, never
by discarding executable rows.

Readiness is evaluated before Company OS admission and is shared by all models
from the same harness/source credential boundary. As of 2026-08-22, both
OpenRouter/Ox Alpha cells are ready; both Codex cells are quota-exhausted until
`2026-08-23T03:48:54+00:00`; Pi/Claude requires login; and OMP/Claude is ready.
These states change with local login/quota and do not alter the six supported
compositions or permit fallback.

The governed rows require `company-os-provider-broker` (or
`COMPANY_OS_PROVIDER_BROKER_EXECUTABLE`). This fork provides it at
`<HSMII_HOME>/scripts/company-os-provider-broker`; it is a deny-by-default
grant validator and ACP adapter launcher. If it is absent or rejects the
server-issued grant, the provider is reported unavailable; the desktop must
not launch the direct CLI as a fallback.

The broker receives only server-owned, non-secret grant metadata: provider,
selected model (when present), company, principal, scopes, run id, and optional
policy version. Provider credentials and the Company OS bearer/principal tokens
stay in the host-side authorization and credential boundaries. The desktop
still sends the selected model through the harness's ACP model option. For
governed Codex and Claude Code lanes, an exact advertised identity and a
successful model-setting response are mandatory; adapter-default fallback is
an error. Pi, OMP, and OpenRouter are additionally hard-bound to the admitted
model at broker launch.

After admission, Codex, Claude Code, and OMP receive one protocol-standard stdio
MCP descriptor in `session/new` / `session/load`. The descriptor launches the
same broker with only non-secret grant metadata; the broker resolves the
mode-0600 Company OS binding and bearer files locally. Pi's pinned ACP adapter
acknowledges but does not wire client MCP descriptors, so the broker creates a
mode-0700 temporary Pi runtime using the pinned `pi-mcp-adapter` extension,
writes the governed configuration to the adapter's canonical isolated
`$PI_CODING_AGENT_DIR/mcp.json`, and passes only the non-secret protected
Company OS auth-home path to the MCP child. The runtime is deleted when Pi
exits. When Pi uses a Codex or Claude subscription, the same temporary runtime
receives only a short-lived access credential for that one selected provider;
refresh tokens and unrelated profile credentials are never copied. Governed
OpenRouter keeps its internal `hsm_acp` MCP
bridge. All three paths enforce the same bounded read-only server scope without
duplicate MCP processes. Direct/local constructors receive no Company OS MCP
configuration.

OpenRouter model discovery is credential-free metadata lookup. A failed lookup
retains the known Ox Alpha policy row, and run admission independently refuses
any selected OpenRouter model that is absent from the governed free-model
catalog. Model discovery never creates a Company OS run receipt and never
switches execution to the direct compatible harness.

For `Company OS → OMP → OpenAI Codex model`, the broker also recognizes the
local Codex subscription store at `CODEX_HOME/auth.json`. It translates only
the nested OAuth fields into a mode-0600 temporary OMP agent database, derives
expiry from the access token, removes `CODEX_HOME` before launch, and cleans up
the temporary database after OMP exits. This is a host-side credential bridge,
not a credential handoff through ACP; a missing or malformed Codex login fails
closed at the provider boundary.
