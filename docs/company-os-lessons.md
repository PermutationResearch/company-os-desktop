# Company OS Desktop: lessons

Moved here on 2026-12-01 from `tasks/lessons.md` in the Company OS repository (`hyper-stigmergic-morphogenesisII`), where they did not belong. The entries are verbatim. Paths that start with `docs/company-os/`, `scripts/` or `src/` refer to that repository; paths that start with `crates/` refer to this one. Add new desktop lessons here.

## 2026-08-17 — Provider wiring is not complete until canonical run admission accepts it

- Evidence: ZeroN could discover OMP, bridge the Codex subscription, and pass
  broker-focused tests, yet every prompt still failed before provider launch.
  The desktop sent `meta.execution_mode=company_os_broker`, while the canonical
  Company OS agent-run route accepts only its normalized execution-mode enum and
  returned HTTP 400.
- Guardrail: verify the real Company OS admission request before declaring a
  governed provider path fixed. Use a canonical execution mode such as `worker`
  and record the concrete transport in `execution_backend`; add a contract test
  for both fields and a live prompt receipt for the selected provider/model.
- Lifecycle note: a completed turn in a persistent ACP session produces a
  journal `done=completed` and a nonterminal `ACP turn completed` receipt while
  the server-owned run remains `running`; terminal settlement belongs to child
  session shutdown, not every prompt boundary.

## 2026-08-18 — Tool telemetry should preserve provenance without dominating the transcript

- Evidence: OMP supplied patch filenames inside raw patch text, but ACP
  normalization discarded them, so ZeroN repeatedly rendered `Patch workspace`.
  The trailing streaming tool group also remained forcibly expanded regardless
  of length, turning normal incremental agent work into a wall of activity rows.
- Guardrail: recover provider-supplied path provenance into typed tool metadata,
  including all paths for multi-file patches. Keep short live groups open for
  useful feedback, compact long groups by default, and preserve expandable
  individual calls and failures.
- Verification: cover provider event normalization, additive transcript
  compatibility, multi-file summaries, and the live-group compaction threshold
  at their separate test seams.

## 2026-08-18 — Document selection must outlive the rendered viewport

- Evidence: ZeroN already registered visible Markdown text for drag selection,
  but the registry was rebuilt from only the virtualized rows painted in each
  frame. Once the anchor row scrolled out, range resolution stopped; no edge
  controller advanced the list while the pointer was held still.
- Guardrail: keep paint geometry frame-local but retain the drag's ordered text
  document and anchor for the gesture lifetime. Merge overlapping virtualized
  windows, resolve the stationary pointer after newly visible rows paint, and
  drive edge motion with a bounded per-frame curve that yields the viewport to
  the user rather than fighting stick-to-bottom.
- Product rule: response-level Copy uses the authored text model, preserving
  raw Markdown and paragraph boundaries while excluding tool/activity chrome;
  partial selection remains independently copyable through the standard
  clipboard shortcut.

Correction: an edge-speed unit test and durable selection model do not prove
selection autoscroll if pointer routing is still element-scoped. The gesture
must be observed at the window boundary, remain armed without fresh mouse-move
events, and stop on release. In GPUI, `Window::on_mouse_event` is paint-only:
install frame-scoped observers from an invisible paint canvas, not from
`Render::render`. Verify both by launching the real executable and by performing
a held drag beyond the visible window edge against a long rendered response.

## 2026-08-22 — Prove governed tools across adapter cold and warm paths

- Evidence: Pi's first successful MCP session used the generic `mcp` proxy, while later sessions
  loaded the adapter cache and emitted `company_os_health` as a direct tool. Both calls worked, but
  receipt normalization initially recognized neither Pi wire shape, leaving a false zero-tool
  summary despite a real result.
- Guardrail: for adapters that promote cached MCP tools, test both the cold proxy envelope and the
  warm direct-tool envelope. A governed turn is complete only when the rendered result, exact
  provider/model binding, and receipt tool identity agree; UI success alone is insufficient.

## 2026-08-22 — Never use catalog size as model policy

- Evidence: Pi advertised only 4 of its 10 built-in Codex models and 3 of its 23 Claude models;
  OMP capped source/global rows so authoritative cached subscription models could never reach the
  picker. All six harness/source routes existed, but “choose any supported model” was therefore
  false at the operator interface.
- Guardrail: compose governed model choices behind one `catalog_for_harness` seam. Preserve every
  authoritative provider-qualified row, use a harness-matched static manifest/cache fallback only
  when authoritative discovery is absent, and solve large menus with UI search/grouping rather
  than truncation. Pin exact-set and no-truncation regressions, then compare pinned manifests with
  the installed harness registry before shipping.

## 2026-08-22 — Provider refusal text is part of the governed product contract

- Evidence: the Company OS broker correctly refused an exhausted Codex subscription before any
  provider prompt or MCP call, but the desktop classified the refusal as generic and forced the
  full cause into a fixed one-line ellipsis. The operator saw `exit code 78` instead of the reset
  instant and could not distinguish healthy fail-closed governance from broken routing.
- Guardrail: controlled broker stderr must survive into both provider-error classification and the
  transcript. Recognize subscription exhaustion as non-retryable billing, prefer the broker's
  actionable cause over nested ACP/process preambles, show it without truncation, and state whether
  a provider turn or MCP call started. Lock the wording with a classifier test and a transcript-row
  test before changing the UI.

## 2026-08-26 — Governed denial verification must bind every typed action kind

- Evidence: structured Company OS denial references, backend lookup, run/action identity, and
  binding receipts all worked, but the desktop verifier accepted only `ToolCall::Exec`. A denied
  typed MCP call therefore reached the final verifier and crashed the turn with “cannot verify this
  native action kind” even though the server had correctly denied it before execution.
- Guardrail: every governed action projection that may carry a denial reference needs an exact,
  fail-closed verifier for its typed payload. MCP receipts must bind the Company OS server, exact
  canonical tool name, and the same two-stage digest used by the hook/backend: recursively sorted
  canonical JSON arguments, then SHA-256 of that `sha256:<hex>` string. Missing arguments,
  different tools/arguments, and missing or malformed references remain fatal.
- Verification rule: observe RED for the supported typed action, pin replay/mismatch negatives,
  exercise the real settlement lifecycle, then run an installed-app prompt that provokes a harmless
  pre-execution denial and proves the same turn continues. Live IPC drivers must pass the exact
  governed model ID; `model: null` tests the admission guard, not the action lifecycle.

## 2026-08-26 — Governed native-action settlement must match the adapter sandbox contract

- Evidence: governed Codex ran in the adapter's default `agent` mode (`on-request` plus a
  workspace-write sandbox). Codex legitimately executed harmless read-only commands without an ACP
  permission callback, while the desktop classified every `Exec` as consequential and then failed
  settlement because no allow receipt could exist. The durable run therefore contained zero action
  receipts; this was an adapter/host contract mismatch, not a dropped database receipt.
- Guardrail: governed Codex must select `read-only` and verify the adapter's returned active mode
  before the first prompt. Only an exact, provider-scoped `codex` + verified `read-only` contract may
  classify a no-callback `Exec` as sandbox-contained read-only. A mode rejection, missing mode, or
  mismatched response is fatal before execution; every unverified provider/mode keeps `Exec`
  consequential and missing/mismatched authorization remains fatal.
- Verification rule: pin RED/GREEN tests for mode preference, response mismatch, sandbox-contained
  read-only settlement, and the unverified fail-closed case. Then verify the installed app with both
  the original harmless command and a successful read-only command, require terminal `completed`
  markers plus durable successful run rows, and confirm no post-hoc action receipt was synthesized.

## 2026-08-26 — Canonicalize semantic emptiness before governed MCP identity comparison

- Evidence: Codex emitted an observed MCP call with `input: {}`, then represented the same
  no-argument call in its permission request with the input omitted. Literal `ToolCall` equality
  rejected the permission as an unbound native action and the turn later failed for having no
  allow receipt.
- Guardrail: normalize only semantically empty MCP argument encodings (`None`, JSON `null`, and an
  empty object) at the shared ACP projection boundary. Preserve exact server, tool, and every
  non-empty JSON value; different arguments or envelopes and missing/mismatched receipts remain
  fatal.
- Verification rule: reproduce the observation-to-permission handoff RED, add server/tool/argument
  substitution negatives, run the full receipt suite, and verify the installed app. Do not claim a
  live completed turn when an independent admission or schema gate stops execution first.

## 2026-09-07 — Native Connect must reach provider approval

- Evidence: the operator rejected a Connect action that opened localhost
  Company Console to configure another service. The direct sign-in RPC now
  checks provider readiness, opens only the provider approval URL when ready,
  and keeps progress, cancellation, completion, and missing setup in Zeron.
  Live Gmail readiness was false, and Connect displayed native setup without
  opening a browser. Isolated fixtures exercised approval URL, callback, and
  explicit saved-account confirmation.
- Guardrail: account sign-in is a product flow, not an admin-page shortcut.
  Keep setup requirements separate from account authorization and checked
  service access. Show plain guidance first and disclose administrator details
  on demand. Never infer usable OAuth registration from an installed harness.
- Selection now reads readiness before presenting Connect. Set up sign-in and
  Check again remain read-only even when an administrator enables OAuth during
  the session. A separate public-RPC fixture verifies one authenticated GET
  with no session or approval URL for both configured and unconfigured hosts.
- Recovery evidence: Browse services showed a transient directory error while
  Refresh only reloaded saved services. Refresh now retries the visible
  directory query too; the read-only directory API returned HTTP 200 afterward.
- Verification: run `RUSTC_WRAPPER= CARGO_PROFILE_DEV_DEBUG=0 cargo test -p zeron-engine --lib --offline company_surfaces::`
  from `external/company-os-desktop`, then exercise native Services in the
  installed build. Real consent still requires the provider registration in
  `docs/company-os/DESKTOP_CONNECTOR_SIGN_IN.md`.

## 2026-09-07 — A connector ends at usable account tools

- Evidence: the operator rejected the native Services setup screen. Outlook
  was absent from the seeded desktop catalog, and direct OAuth stored an account
  that Executor-backed tools did not consume. A provider login and a tool-count
  badge were insufficient evidence of the requested connector experience.
- Guardrail: validate the entire chain: app discovery, provider approval,
  account identity, canonical credential broker, explicit account selection,
  admitted tool execution, health, and reconnect. Platform app registration is
  an installation responsibility; keep it out of the ordinary account flow.
- Keep company overrides ahead of platform defaults. A newer login must revoke
  older refresh claims, and refresh token/client reads must share the claimed
  version. Revalidate connector availability after external approval returns.
- Identity lookup proves identity. Record checked service access only after a
  data API read; document-specific APIs stay unverified until their first read.
  Treat per-document 404 separately from credential revocation.
- Provisioning follow-up: the operator explicitly asked why provider OAuth
  had not been configured. Local environment files contained no registrations,
  but the existing Chrome sessions had Google Cloud access and Gestion Velora
  Entra administrator access. Those sessions enabled creation of a dedicated
  Google project and a tenant-scoped Microsoft native application. After its
  registration was saved, Microsoft readiness passed and Zeron showed Connect.
  Inspect authorized provider consoles before treating absent local client
  settings as a user-only blocker. Carry setup through configuration and live
  verification; distinguish a registration, saved consent, and checked access.
  If automatic approval review blocks a concrete provider change, state the
  exact rejected audience/permission/API set, request that approval, and keep
  the prepared provider form available. Do not claim that pending setup ran.
- Verification: Company UI and CompanySurfaces fixtures, focused account-catalog
  and request-construction tests, then the installed app. The SQL provisioning
  and reconnect fixture uses isolated temporary tables with rollback; it does
  not establish production RLS/admission or live provider access. See
  `docs/company-os/DESKTOP_UX_VERIFICATION_2026-09-07.md` for exact evidence.

## 2026-09-07 — Connector setup belongs to the product operator

Repeated user correction: customers should click Connect, approve at the provider,
and see the account in Company OS. An OAuth button or environment template alone
is not completed provider setup. Keep registration details secondary and report
client registration, deployment, consent, and verified API reads separately.
Provider contracts differ: Slack uses bot installation responses, Notion uses
Basic-auth JSON with a version header and nullable refresh tokens, and modern
Stripe Connect returns an account binding that must accompany platform-key reads.
Verification: `python3 scripts/company-os-oauth-contract-tests.py`; desktop engine
`cargo test -p zeron-engine --lib --offline company_surfaces::connector_sign_in_tests::`.
See `docs/company-os/DESKTOP_CONNECTOR_SIGN_IN.md` for exact configuration and
uncompleted external registration steps.

## 2026-09-07 — Agent management starts with the job

User feedback on the long desktop settings form: make it easier to understand
what an agent does, manage its capabilities, and adapt it through conversation.
Lead the profile with responsibilities, assigned skills, supervision and recent
work. Offer conversational instruction proposals with editable current/proposed
review and an explicit Apply action. Keep proposals separate from saved settings;
skills and behavioral instructions do not grant account access or enforce approvals.
Verification: desktop `cargo test -p zeron-ui --offline company::` and
`cargo test -p zeron-engine --offline --lib agent_adaptation`; native walkthrough
must separately verify real proposal generation before claiming chat works.
Follow-up correction: adaptation should look like the existing Home chat. Reuse
its composer frame, inset send arrow, starter prompts and transcript styling;
avoid introducing a separate bordered form with explanatory paragraphs. Verify
the installed empty, typing and multiline states alongside the Home reference.

## 2026-09-07 — Form spacing and connection pages need the actual visual reference

- Evidence: the operator rejected text vertically centered inside tall fixed
  agent-blueprint fields after asking that it not sit against their top edges.
  They also rejected the flat green callback page and supplied a violet grain,
  halftone, charcoal-frame reference. Company OS should be the only visible brand,
  retaining the bold wordmark treatment instead of a secondary subtitle.
- Guardrail: address field-spacing feedback with comfortable padding and compact
  content-driven height before centering text in oversized multiline boxes.
  Use the supplied background reference's texture, palette, and composition;
  do not substitute an unrelated generic theme or embed its phone/chat screenshot.
  Keep approval received distinct from an account confirmed saved.
- Verification: build the desktop from `external/company-os-desktop`; inspect
  the installed blueprint's empty, short, wrapped, and overflowing states, then
  preview all callback outcomes at desktop and narrow widths. Report any checks
  that could not be completed instead of treating a build as visual verification.

## 2026-09-08 — Wallpaper previews must preserve the picture's composition

- Evidence: the Moonlit ride preview cropped out the rider and horse along the
  lower edge, while its caption overlapped the terminal lettering in the artwork.
- Guardrail: fit the complete image inside a proportional preview. Place the
  caption and sample controls outside the artwork; a shallow cover-cropped banner
  is unsuitable for judging which wallpaper to choose.
- Verification: build `company-os-desktop`, then inspect Settings → Appearance
  with Moonlit ride selected in the installed app. Confirm that the full subject
  is visible, labels do not overlap the picture, and the gallery remains scrollable.

## 2026-09-14 — A desktop window opens only after its managed API is healthy

- **Evidence:** the installed Company OS app rendered an `Offline` badge and a
  raw `127.0.0.1:3847` refresh error while its launcher was still starting; an
  update had also discarded the exact private-development migration allowlist,
  causing `hsm_console` to exit its provenance check.
- **Guardrail:** preserve an existing exact unpublished-migration authorization
  across app updates, keep auto-migration disabled, and gate native window
  creation on a successful `/api/company/health` response while retaining the
  launcher as the live supervisor. Never use launcher-process exit as readiness.
- **Verification:** cold-stop the repo-owned stack, open the installed app, prove
  API health returns 200, and inspect Workflows for live records with no offline
  badge or raw transport error.

## 2026-10-02 — Company identity opens Home; models belong in chat

- **Evidence:** the desktop's Model chat link inherited the Company OS work
  draft and hid the OMP/Codex/Claude picker. A background Console session
  refresh also replaced a working desktop company with a binding that returned
  401 on the desktop principal-session route.
- **Guardrail:** admit a verified company to Home without waiting for model or
  proof setup. Open Model chat with provider choices visible immediately. A
  browser refresh may renew only the same verified desktop company; a switch
  must verify the exact desktop principal binding before replacing it.
- **Verification:** build the desktop, inspect Home → Model chat → model picker
  in the installed app, then reload the Console and confirm the active desktop
  company remains the same.

## 2026-10-03 — Harness choices must match host admission

- **Evidence:** the desktop picker could fall back to every catalog descriptor
  when none was enabled, including uninstalled or unbrokered agents, and could
  reinsert a disabled harness from an existing chat. A local model preview could
  also appear selectable before the host catalog replied.
- **Guardrail:** offer only installed, enabled Company OS broker adapters;
  confirm the selected model with the host and recheck harness availability at
  run dispatch. Keep model providers such as OpenRouter inside the executing
  harness's model list. Keep Pi Durable and Hermes out of the production picker
  until each has its own governed adapter and receipt path.
- **Verification:** in `external/company-os-desktop`, run the focused
  `offered_harnesses_follow_the_catalog_enabled_flags` UI test and
  `production_run_resolution_checks_enablement_and_broker_identity` engine
  test, then open the desktop picker against a host with Pi and OMP installed.
