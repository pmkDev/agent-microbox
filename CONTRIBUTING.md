# Contributing

Contributions are welcome, from a typo to a feature. Agent-microbox is maintained by one person, so small pull requests with a clear reason get in fastest.

**Found a security hole?** Do not open an issue or a pull request for it. Report it privately: on the **Security** tab, choose [**Report a vulnerability**](https://github.com/pmkDev/agent-microbox/security/advisories/new).

## Before you start

1. **Open an issue first,** or comment on an open one, and wait for an answer before you put work into it. A typo or a broken link needs no issue.
2. **One topic per pull request.** Everything in the diff serves what the title says. Other things you find on the way get their own issue.
3. **Read [AGENTS.md](AGENTS.md).** It has the rules, commands and conventions for people and coding agents alike; [GLOSSARY.md](GLOSSARY.md) has the terms.

## The pull request

- **Show that it works.** A bug fix starts with a commit whose test fails, and the next commit fixes it. New behaviour comes with a test.
- **Fill in the [template](docs/pull_request_template.md):** what changes, the evidence, and what could go wrong. Name the issue (`Closes #<n>`).
- **Run the checks** before you push:

  ```sh
  cargo fmt --all --check
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked
  ```

  You do not need KVM for these. The process recorder in `images/base/recorder` is a workspace of its own: run them there too. CI runs the tests that boot real boxes.

- **Sign your commits,** so that GitHub shows them as [Verified](https://docs.github.com/en/authentication/managing-commit-signature-verification/signing-commits): `main` requires it.
- **Coding agents are fine.** You answer for every line all the same: say that you used one, and be able to explain the change yourself.
- **No real secrets,** also not in tests. Use obvious dummies (`dummy-secret-0000`).

## Parts that need more care

A change to one of these needs an issue in which the maintainer has agreed to it, and is not mixed with unrelated changes:

| Part | Why |
|---|---|
| `.github/`, `images/` | They run with rights, and what they build is signed and released. |
| Dependencies, lockfiles, image digests, `renovate.json`, `.grype.yaml` | They decide which foreign code comes in, and the diff does not show it. |
| `SECURITY_INVARIANTS.md`, `docs/adr/`, `profiles/`, and all code that an [invariant](SECURITY_INVARIANTS.md) covers: egress, secrets, signatures, the runtime, the patch check | They are the box, and the box is the only security boundary. |
| `AGENTS.md`, `CLAUDE.md`, `.claude/`, `.amp.toml` | Coding agents follow them. |

## Releases

Versions are 0.x: any release can break something, and its notes say what. **Only the newest 0.x release gets fixes;** there are no fixes for older ones. A pull request that raises the version adds its notes, `release-notes/v<version>.md` ([how they look](images/README.md#cli-image)).

## What happens then

1. **CI waits for the maintainer.** Workflows of a pull request from outside start only once the maintainer has looked at the diff and approved the run. After each push that can take a while.
2. **Code scanning** looks for security holes in the code (CodeQL) and in the workflows ([zizmor](https://docs.zizmor.sh/)). It finds known patterns, not every hole, and replaces no review.
3. **The review** reads the parts above first, then asks: does the diff do only what the title says, does a test prove it, and is every line understood? What is unclear is asked, not merged.
4. **Only the maintainer merges.** A pull request that does not fit is closed with a reason.

Your contribution is licensed like the repository: Apache-2.0, see [LICENSE](LICENSE).
