# Desktop runtime capability matrix

The desktop treats Company OS as the governance boundary and Codex/OMP as
provider runtimes. A provider choice is never a second authority.

| Selection | Supported | Governance boundary | Notes |
| --- | --- | --- | --- |
| Company OS → Codex | Yes | Company OS provider broker | One admitted Codex runtime; receipts settle on the Company OS run. |
| Company OS → Oh My Pi | Yes | Company OS provider broker | One admitted OMP runtime; the OMP model catalog remains provider-owned. |
| Company OS → OMP → OpenAI Codex model | Yes | Company OS provider broker | OMP selects an `openai-codex/<model>` through its ACP model option; the Codex model is not a second ACP runtime. |
| Company OS → Claude Code / Pi | Yes | Company OS provider broker | Same contract as Codex and OMP. |
| Direct Codex | Yes, explicit | Local/development only | Select only with `COMPANY_OS_DESKTOP_RUNTIME=direct`; not Company OS business truth. |
| Direct OMP | Yes, explicit | Local/development only | Same direct-lane limitation. |
| Codex ACP runtime inside OMP | No | — | A second agent runtime is still unsupported; use the provider-qualified Codex model row above. |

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
still sends the selected model through OMP's ACP `session/set_config_option`
flow; the broker may use the metadata to seed its own provider configuration.

For `Company OS → OMP → OpenAI Codex model`, the broker also recognizes the
local Codex subscription store at `CODEX_HOME/auth.json`. It translates only
the nested OAuth fields into a mode-0600 temporary OMP agent database, derives
expiry from the access token, removes `CODEX_HOME` before launch, and cleans up
the temporary database after OMP exits. This is a host-side credential bridge,
not a credential handoff through ACP; a missing or malformed Codex login fails
closed at the provider boundary.
