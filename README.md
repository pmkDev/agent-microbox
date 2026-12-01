# agent-microbox

Run vendor-neutral coding agents (Claude Code first, others later) inside microVMs, with the **box as the only security boundary**.

agent-microbox is a Rust CLI on top of [microsandbox](https://github.com/superradcompany/microsandbox). It starts one microVM per task, lets the agent work with full permissions inside it, and enforces everything that matters from the host:

- **Deny-by-default egress**: only reviewed hostnames are reachable; every blocked attempt becomes a structured event.
- **Secrets as placeholders**: the guest never sees real credentials; the host substitutes them only for allowed destinations.
- **Copied-in workspace, patch-only output**: the agent works on a copy of a clean checkout, with no host mount; only a validated patch leaves the box.
- **Policy as code**: profiles and per-project policies are versioned TOML, read from the reviewed default branch, never from the agent's working tree.
- **Signed images**: the CLI only boots pinned, signature-verified images.
- **No KVM, no box**: there is no weaker fallback mode.

> **Status:** pre-alpha. Design is settled, implementation has not started. See `docs/` once the scaffolding lands.

## License

Apache-2.0, see [LICENSE](LICENSE).
