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
- Commits made in the maintainer's agent sessions have the author `Philipp Koulen <4198905+pmkDev@users.noreply.github.com>` (outside contributors keep their own). Set only the author, e.g. with `git commit --author=...`: leave the preconfigured committer and signing settings alone, because the ruleset needs them. Keep the `Co-Authored-By` and `Claude-Session` trailers.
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
- The PR body fills in the [pull request template](docs/pull_request_template.md) and names its ticket (`Closes #<n>`); the ticket links to its spec.
- Fix findings that come up along the way in the same PR when they belong to the change, and list them in the description. A finding that is a topic of its own gets its own issue.
- A bug fix has two commits: first the regression test, which fails, then the fix. `main` gets one squashed commit per PR, so this proof stays readable in the PR.
- Do not stack PRs. When a ticket builds on another one, wait until that one is merged.

## Commands

Cargo workspace: `crates/microbox` (library, main seam `run()`), `crates/microbox-microsandbox` (the runtime adapter), and `crates/microbox-cli` (the `microbox` binary, a thin shell over `run()`). `images/base/recorder` (the process recorder in the base image) is a workspace of its own, with its own `Cargo.lock`: run the checks there too.

```sh
cargo build                                   # build
cargo fmt --all --check                       # format check (cargo fmt to fix)
cargo clippy --all-targets -- -D warnings     # lint
cargo test                                    # L1 tests (no KVM needed)
cargo run -p microbox-cli -- run --task "echo hi" --json
(cd images/base/recorder && cargo test)       # the recorder; fmt and clippy the same way
cargo deny --locked check                     # advisories, licences, sources (deny.toml)
install/test/run.sh built target/release/microbox   # install.sh in a fresh Ubuntu; needs Docker and network
```

CI (`.github/workflows/ci.yml`) runs the format check, lint and L1 tests on every push and pull request. `.github/workflows/deny.yml` checks the crates of both workspaces with cargo-deny on every pull request, on every push to `main` and daily, and writes the licences that a release ships with the binary (`images/cli/third-party-licences.sh`), to see that it still can. `.github/workflows/install.yml` runs `install.sh` in a fresh Ubuntu 24.04 container, and the tests of `install.ps1` on Windows (`install/test/windows.ps1`, also with PowerShell 7 on Linux), on every pull request and on every push to `main` ([docs/install.md](docs/install.md#how-it-is-tested)). `.github/workflows/l2.yml` boots real boxes for the required checks `contract`, `run-l2` and `binary-l2` on every pull request and on every push to `main`. A pull request into `main` that changes only text and images skips these box runs; the three checks still report. Text and images are: Markdown in the root; Markdown and images (`.gif`, `.jpeg`, `.jpg`, `.png`, `.svg`, `.webp`) under `docs/`; `LICENSE`, `.github/FUNDING.yml`, `.github/pull_request_template.md` and `.github/PULL_REQUEST_TEMPLATE.md`; `.md` and `.yml` files directly in `.github/ISSUE_TEMPLATE/`; `.md` files directly in `.github/PULL_REQUEST_TEMPLATE/`. A link or a submodule never counts, nor does a file whose name has non-ASCII or other characters that git quotes. Neither does text that a build or test reads: `docs/architecture.md`, `docs/configuration.md` and `docs/install.md` today. When a build or test starts to read another such file, add it to `.github/scripts/box-changes.sh`, its test and this list. That script decides, and any doubt runs everything.

`.github/workflows/code-scanning.yml` looks for security holes: zizmor in the workflows, and CodeQL, whose findings are on the Security tab and, for a pull request, in the check `CodeQL`.

`.amp.toml` repeats the commands of `ci.yml`, the lockfiles and the Rust version of `images/base/Dockerfile` for AMP's boxes ([docs/amp.md](docs/amp.md)): change them together.

## Agent skills

### Issue tracker

Tickets are GitHub issues in `pmkDev/agent-microbox`; specs live in `docs/spec/` and the spec issue only links to them. See `docs/agents/issue-tracker.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.
