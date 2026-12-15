# Company OS Desktop

Company OS Desktop is the governed native workspace for operating a company
with AI. Company OS owns company identity, permissions, task admission,
approvals, memory, evidence, receipts, and outcomes. Models and agent harnesses
are interchangeable execution adapters inside that boundary.

The production desktop has no direct provider mode. Claude Code, Codex, Pi,
Oh My Pi, and OpenRouter are selectable only when their runs cross the Company
OS provider broker. An adapter without a governed broker implementation is not
registered in the customer runtime.

The customer application is the native GPUI shell built from `apps/zeron` as
the `company-os-desktop` binary (`crates/ui` renders it); `scripts/package-macos.sh`
and the parent repository's installer ship exactly that binary. The reusable
Rust engine, typed RPC, projections, and packaging sit behind it. The GPUiX
port under `apps/gpuix/` is abandoned (parent ADR 0004, 2026-09-16) and is not
a product surface. See
[`COMPANY_OS_FORK.md`](COMPANY_OS_FORK.md) for the authority boundary,
dogfooding contract, runtime composition, and upstream attribution.

## Company chat and model comparison

Home opens directly to chat, including while the local service is starting.
Choose a starting prompt or type your own. A starter fills an empty draft.
You can edit it and attach files before sending. Select **Workspace** for
company records and Bots, or for sign-in and recovery if disconnected.
**Back to chat** returns to your draft. Running company work still requires
an authorized workspace and an available provider.

Home uses the verified company's name and up to three suggestions from the
current workspace. Pending decisions, blockers and overdue work come first.
The selected goal helps order work within a group. Suggestions refresh with
the company records and stay local until you decide to send a draft. Without
a verified company, Home offers general planning prompts. Project names
include a parent folder when two folders share the same name. Search accepts
folder paths, and hovering a row shows its full path.

Open the model chip to see the host's models. The group icon shows all
providers. Recent labels refer to models configured on the six most recently
used distinct chat routes on the device. Use a provider icon to narrow the list.
On wide windows, select a model from the list or from the Frontier chart.
On small windows the list retains model selection and routing.

The chart compares estimated intelligence (Int) against list price per million
tokens ($/M, three input tokens per output token) on a logarithmic price axis.
Larger markers indicate faster output. The line connects the highest scores
that improve on cheaper models. Purple marks the assignment. Free models and
models without comparable metrics remain in the list. Prices are estimates.
The provider controls access and billing.

Star models, open Favorites and select a role to enable automatic routing among
your favorites. Balanced weighs quality, speed and price. Deep favors quality,
Fast favors output speed and Value favors lower costs. Use `@deep`, `@fast`,
`@value` or `@balanced` to rank the current list without enabling an automatic
route. Picking a specific model returns to a fixed selection.

Auto uses the current host's confirmed catalogs. It prefers ready models over
models with uncertain status and excludes unavailable models. A refreshed
catalog can change the selected route before the next turn. A running turn
is never resubmitted automatically. The broker checks the selected provider
and model again at admission. Existing side chats keep their provider.
Favorites are saved on the device. The automatic role lasts for the current
conversation until you switch chats or pin a model.

The native build includes [offline comparison metadata](crates/ui/src/pickers/metrics.LICENSE).
From the HSM-II root, run `node scripts/sync-company-desktop-models.mjs --check`
to compare the native snapshot and ranking rules with the local workspace.
Omit `--check` to refresh the generated files. No model credentials are copied.

## Development

```bash
cargo test -p zeron-harness
cargo test -p zeron-engine
cargo build --release -p company-os-desktop
```

Some internal crate names and compatibility environment variables retain the
upstream Zeron/Comet names while the fork is migrated. They are implementation
lineage, not a customer brand or an authority boundary.

This fork is based on [`zeronsh/comet`](https://github.com/zeronsh/comet) and
remains licensed under the [MIT License](LICENSE).
