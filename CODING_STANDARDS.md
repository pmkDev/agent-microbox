# Coding standards

## Security first

[SECURITY_INVARIANTS.md](SECURITY_INVARIANTS.md) is part of these standards. A breach of an invariant is a **hard violation**. Every invariant needs a test at the layer it names.

## Rust

- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` are clean.
- No `unwrap()` / `expect()` outside tests, except for invariants that are truly impossible to violate, with a comment saying why.
- No `unsafe`. If it ever becomes necessary, it needs an ADR.
- Library crates use typed errors (`thiserror`); only the binary uses `anyhow`.
- Exit codes are part of the public interface: stable, documented in `docs/configuration.md`, tested.
- Every command supports `--json` output for machine callers. Human output is for humans only; never parse it. One exception: `microbox setup` leads a person through steps and has `--json` only with `--check`.

## Architecture

- **Runtime adapter rule:** types from the `microsandbox` crate appear only inside the runtime adapter module. Everything else talks to the `SandboxRuntime` interface. An architecture test enforces this ([ADR-0002](docs/adr/0002-microsandbox-behind-an-adapter.md)).
- The interface is shaped by our model (policy, workspace, secrets, limits, events), not by the runtime's API.
- Keep the trusted computing base small. Every new dependency is justified in the PR description; prefer the standard library.
- Prefer deep modules: small interfaces, a lot of behaviour behind them (see `/codebase-design`).

## Configuration

- TOML, validated against a schema at load time. Unknown keys are errors.
- Every allow-list entry and every limit increase carries a `reason`.

## Tests

- Test external behaviour at agreed seams, not implementation details.
- Security behaviour is proven by tests, never by comments or docs alone.
- Tests that need KVM fail without it. No `#[ignore]` to get green.
- Fixtures contain obvious dummies only (`dummy-secret-0000`), never real tokens.

## Docs

- A behaviour change updates `docs/architecture.md`, `docs/configuration.md` or `docs/limits.md` in the same PR.
- Use [GLOSSARY.md](GLOSSARY.md) terms.
- Decisions that are hard to reverse get an ADR in `docs/adr/`.
