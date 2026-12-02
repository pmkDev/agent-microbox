# agent-microbox

Run vendor-neutral coding agents (Claude Code first, others later) inside microVMs, with the **box as the only security boundary**.

agent-microbox is a Rust CLI on top of [microsandbox](https://github.com/superradcompany/microsandbox). It starts one microVM per task, lets the agent work with full permissions inside it, and enforces everything that matters from the host:

- **Deny-by-default egress**: only reviewed hostnames are reachable; every blocked attempt becomes a structured event.
- **Secrets as placeholders**: the guest never sees real credentials; the host substitutes them only for allowed destinations.
- **Copied-in workspace, patch-only output**: the agent works on a copy of a clean checkout, with no host mount; only a validated patch leaves the box.
- **Policy as code**: profiles and per-project policies are versioned TOML, read from the reviewed default branch, never from the agent's working tree.
- **Signed images**: the CLI only boots pinned, signature-verified images.
- **No KVM, no box**: there is no weaker fallback mode.

> **Status:** pre-alpha, proof of concept in progress. The host side is implemented and covered by L1 tests (policy, events, workspace and patch validation, limits and lifecycle, secrets and redaction, hooks, image verification). The real microsandbox adapter, integration tests with a real VM (L2) and the end-to-end run with Claude Code (L3) are in progress. Until the first images are published, every run without `--dev-image` is refused. Progress: [spec issue #2](https://github.com/pmkDev/agent-microbox/issues/2).

## Documentation

- [Architecture](docs/architecture.md), [configuration](docs/configuration.md) and [limits](docs/limits.md)
- [Security invariants](SECURITY_INVARIANTS.md) and [decision records](docs/adr/)
- [Proof-of-concept spec](docs/spec/poc.md)

## Build and test

```sh
cargo build
cargo test        # L1 tests, no KVM needed
```

See [AGENTS.md](AGENTS.md) for the full command list.

## License

Apache-2.0, see [LICENSE](LICENSE).
