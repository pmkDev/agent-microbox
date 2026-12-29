# ADR-0002: microsandbox, pinned, behind an adapter

- Status: accepted
- Date: 2026-12-01

## Context

microsandbox (Apache-2.0, libkrun-based) provides microVMs with default-deny egress, TLS inspection and host-side secret substitution. It is pre-1.0 (0.8.4 on 2026-12-01) and excludes its public SDK/CLI/HTTP API from compatibility guarantees.

## Decision

- Use the Rust SDK, pinned exactly (`=x.y.z` in `crates/microbox-microsandbox/Cargo.toml`). The CLI aborts if the host runtime version differs.
- Updates only via dependency PRs that pass L2 and the contract test.
- Own narrow interface `SandboxRuntime`, shaped by our model (start, events, exec, collect patch, destroy). Only the `microsandbox` adapter knows the SDK; an architecture test forbids its types elsewhere.
- No second adapter in the PoC. The exit path (libkrun directly, Firecracker or Cloud Hypervisor plus an own egress proxy) is documented in `docs/limits.md`.

## Consequences

Runtime upgrades are deliberate and tested. Switching runtimes costs one adapter plus the egress proxy, not a rewrite.
