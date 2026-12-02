# agent-microbox: instructions for coding agents

agent-microbox is a Rust CLI that runs vendor-neutral coding agents inside microVMs (via microsandbox). **The box is the only security boundary.** Everything in this repo serves that sentence.

## Read first

1. [SECURITY_INVARIANTS.md](SECURITY_INVARIANTS.md): non-negotiable rules. A change that breaks one is wrong, however good it looks otherwise.
2. [GLOSSARY.md](GLOSSARY.md): use these terms in code, tests, issues and docs.
3. [docs/adr/](docs/adr/): decisions already made. Surface conflicts explicitly; do not silently override.
4. [CODING_STANDARDS.md](CODING_STANDARDS.md): how code is written here.
5. The current spec under [docs/spec/](docs/spec/).

## Working rules

- Work on a branch, open a PR against `main`. Never push to `main` directly.
- Tests first at agreed seams (`/tdd`). Security behaviour is proven by a test, never by a comment.
- A test that needs KVM fails when KVM is missing. Never skip it, never mark it ignored to get green.
- Keep the trusted computing base small: no new dependency without a reason in the PR description.
- Update the affected doc (`docs/architecture.md`, `docs/configuration.md`, `docs/limits.md`) in the same PR as the behaviour change.
- Never write secrets, tokens or real credentials anywhere in the repo, including tests and fixtures. Use obvious dummies (`dummy-secret-0000`).
- Do not modify `.github/workflows/` unless the ticket explicitly asks for it.

## Commands

Cargo workspace: `crates/microbox` (library, main seam `run()`) and `crates/microbox-cli` (the `microbox` binary, a thin shell over `run()`).

```sh
cargo build                                   # build
cargo fmt --all --check                       # format check (cargo fmt to fix)
cargo clippy --all-targets -- -D warnings     # lint
cargo test                                    # L1 tests (no KVM needed)
cargo run -p microbox-cli -- run --task "echo hi" --json
```

CI (`.github/workflows/ci.yml`) runs the format check, lint and L1 tests on every push and pull request.

## Agent skills

### Issue tracker

Tickets are GitHub issues in `pmkDev/agent-microbox`; specs live in `docs/spec/` and the spec issue only links to them. See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.
