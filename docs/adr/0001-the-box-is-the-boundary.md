# ADR-0001: The box is the only security boundary

- Status: accepted
- Date: 2026-12-01

## Context

Coding agents are exposed to prompt injection through everything they read: repository content, issues, web pages, package registries. Agent-side protections (permission prompts, agent hooks, agent sandboxes) are configured by the agent's own runtime and can be switched off by a hijacked agent.

## Decision

- Treat the agent, its model output and everything inside the box as compromised.
- Trusted: the host CLI and the runtime (the trusted computing base, kept small). Images are trusted only when signed and pinned; configuration only when reviewed on `main`.
- The model provider is just one egress destination; its credential is a secret like any other.
- Inside the box the agent runs with **maximum permissions** (e.g. Claude Code `bypassPermissions`); its own sandbox is disabled. Agent hooks may exist for convenience, never as a security control.
- Local use (WSL) gets exactly the same policies as CI. There is no relaxed local mode.

## Consequences

One test suite covers every agent, because security never depends on agent features. Agents run headless. Every security claim must be enforced and tested outside the agent.
