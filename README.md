# agent-microbox

Run vendor-neutral coding agents (Claude Code first, others later) inside microVMs, with the **box as the only security boundary**.

agent-microbox is a Rust CLI on top of [microsandbox](https://github.com/superradcompany/microsandbox). It starts one microVM per task, lets the agent work with full permissions inside it, and enforces everything that matters from the host:

- **Deny-by-default egress**: only reviewed hostnames are reachable; every blocked attempt becomes a structured event.
- **Secrets as placeholders**: the guest never sees real credentials; the host substitutes them only for allowed destinations.
- **Copied-in workspace, patch-only output**: the agent works on a copy of a clean checkout, with no host mount; only a validated patch leaves the box.
- **Policy as code**: profiles and per-project policies are versioned TOML, read from the reviewed default branch, never from the agent's working tree.
- **Signed images**: the CLI only boots pinned, signature-verified images.
- **No KVM, no box**: there is no weaker fallback mode.

> **Status:** pre-alpha. The proof of concept (M0 to M4) is implemented: host side with L1 tests, the microsandbox adapter with integration tests on a real VM (L2) and an end-to-end run with Claude Code (L3), signed and pinned images. Open before the spec is closed: the first deny-by-default loop on a real task. Progress: [spec issue #2](https://github.com/pmkDev/agent-microbox/issues/2).

## Documentation

- [Architecture](docs/architecture.md), [configuration](docs/configuration.md) and [limits](docs/limits.md)
- [Security invariants](SECURITY_INVARIANTS.md) and [decision records](docs/adr/)
- [AMP on this repository](docs/amp.md): what `.amp.toml` checks and what it cannot
- [Proof-of-concept spec](docs/spec/poc.md)

## Build and test

```sh
cargo build
cargo test        # L1 tests, no KVM needed
```

See [AGENTS.md](AGENTS.md) for the full command list.

## Contributing

Contributions are welcome: [CONTRIBUTING.md](CONTRIBUTING.md) says how, which parts need more care, and how to report a security hole.

## How this was built

agent-microbox is a personal project, implemented with [Claude Code](https://claude.com/claude-code) as the coding agent, from a [spec](docs/spec/poc.md) split into [tickets](https://github.com/pmkDev/agent-microbox/issues?q=is%3Aissue).

**Why one pull request is so large:** most of the proof of concept reached `main` in one step, through [PR #21](https://github.com/pmkDev/agent-microbox/pull/21), with about 27,000 added lines. Its path is still there: the tickets it closes, and its commits, many of which name their ticket. New features no longer work that way: each ticket gets its own pull request against `main` ([rules](AGENTS.md#work-packages)).

## License

Apache-2.0, see [LICENSE](LICENSE).
