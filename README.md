# Company OS Desktop

Company OS Desktop is the governed native workspace for operating a company
with AI. Company OS owns company identity, permissions, task admission,
approvals, memory, evidence, receipts, and outcomes. Models and agent harnesses
are interchangeable execution adapters inside that boundary.

The production desktop has no direct provider mode. Claude Code, Codex, Pi,
Oh My Pi, and OpenRouter are selectable only when their runs cross the Company
OS provider broker. An adapter without a governed broker implementation is not
registered in the customer runtime.

The canonical customer renderer is `apps/gpuix/`. The reusable Rust engine,
typed RPC, projections, and packaging remain behind that thin shell. See
[`COMPANY_OS_FORK.md`](COMPANY_OS_FORK.md) for the authority boundary,
dogfooding contract, runtime composition, and upstream attribution.

## Development

```bash
cargo test -p zeron-harness
cargo test -p zeron-engine
bun --cwd apps/gpuix run typecheck
bun --cwd apps/gpuix test
```

Some internal crate names and compatibility environment variables retain the
upstream Zeron/Comet names while the fork is migrated. They are implementation
lineage, not a customer brand or an authority boundary.

This fork is based on [`zeronsh/comet`](https://github.com/zeronsh/comet) and
remains licensed under the [MIT License](LICENSE).
