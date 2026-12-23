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

## Work packages

Anyone reading the repository later must be able to follow how a feature came about: from the spec to its tickets, and from each ticket to its pull request.

- One ticket, one PR, directly against `main`. No integration branch and no collective PR that brings in several tickets at once.
- A feature starts as a spec, split into sub-issues. Cut each ticket by what it delivers, not by a number of lines: it is one piece of behaviour that can be reviewed and reverted on its own.
- The PR description names its ticket (`Closes #<n>`), and the ticket links to its spec.
- Fix findings that come up along the way in the same PR when they belong to the change, and list them in the description. A finding that is a topic of its own gets its own issue.
- A bug fix has two commits: first the regression test, which fails, then the fix. `main` gets one squashed commit per PR, so this proof stays readable in the PR.
- The PR body follows Matt Pocock's [`pr` skill](https://github.com/mattpocock/skills/blob/main/skills/engineering/pr/SKILL.md). **Summary** shows the change with the smallest visual that makes it clear: a diff sketch, a tree, a call flow or a Mermaid diagram. **Evidence** shows before and after from real runs, and names what is not proven. **Merge Danger** names the door (one-way or two-way) and the blast radius, and any step the maintainer has to take.
- Before the merge, reviewers who did not write the change check it on two separate axes: **Spec** (does it do what the ticket and its spec ask, no less and no more?) and **Standards** (does it follow this repository's rules?). Both reports go into the PR and are not merged into one.
- Do not stack PRs. When a ticket builds on another one, wait until that one is merged.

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
