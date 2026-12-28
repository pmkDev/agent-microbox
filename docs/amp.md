# AMP on this repository

[AMP](https://github.com/pmkDev/agent-microbox-platform) can run a coding agent on this repository and then check its patch in a second box. [`.amp.toml`](../.amp.toml), AMP's [repository config](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/repository-config.md), says what both boxes need: the lockfiles, Rust 1.97.0, the checks, and a larger disk. AMP reads it from the run's start commit, so an agent cannot change the checks of its own run. It needs AMP's full mode; lite mode refuses a repository with this file.

## The checks

They are the commands of [`ci.yml`](../.github/workflows/ci.yml), without a model and without a network: format check, lint and L1 tests, for the workspace and for the process recorder's own workspace. The quick ones come first, because all of them share one time limit.

## What a box cannot run

**A patch to a part in this list is not proven by the checks.** CI runs L2 and the image and bundle builds on the pull request. L3 runs only on `main` and by hand, the release build only for a tag and by hand.

| Not run | Because |
|---|---|
| L2: `contract`, `run-l2`, `binary-l2` | They boot boxes, and a box has no KVM. They also need the runtime, cosign, the published images and, for `contract` and `run-l2`, Docker. |
| L3 | KVM and a model credential |
| Code behind the features `l2` and `l3` | Neither feature is on, so the checks do not even compile it, like `ci.yml`. A patch that breaks an L2 test's build passes. |
| The image, toolchain bundle and release builds, and their scans | Docker, a network, Grype |
| The workflows themselves | Only the L1 tests that read them run. zizmor and CodeQL ([`code-scanning.yml`](../.github/workflows/code-scanning.yml)) are not in the box. |

Tests that need KVM still [fail without it](../SECURITY_INVARIANTS.md): they are not among the checks, and nothing skips them.

## Versions

A toolchain in `.amp.toml` has to be a bundle that agent-microbox has released, in the release that AMP pins. A run with another version ends before its box starts. [Tests](../crates/microbox-cli/tests/amp_config.rs) fail when a lockfile is not named, when the checks are not the commands of `ci.yml`, when a toolchain has no pinned bundle in [`toolchain-digests.json`](../images/toolchain-digests.json), or when its Rust is not the one that [`images/base/Dockerfile`](../images/base/Dockerfile) builds the process recorder with. They cannot tell whether AMP already pins a release with that bundle.

So a new Rust version for the recorder's image needs its [bundle](../images/README.md#adding-a-bundle-or-a-version) first, and Renovate proposes that image only after a tick in the [dependency dashboard](https://github.com/pmkDev/agent-microbox/issues/69). Without the bundle, its pull request is red. The rest of CI and the release use the Rust that GitHub's runner has, which is usually newer: its Clippy can report what the check `lint` does not.

## What has been tried, and what has not

Tried on 2026-12-27 on a machine without KVM: AMP's own code fetched the 582 packages (86 MiB) and ran its check script in a container without a network, limited to 2 CPUs and 4 GiB, with a Debian like `microbox-base` and the Rust bundle built from this repository. All six checks passed in 7 of the 27 minutes that a run with the default time limit leaves them. They wrote 8.2 GiB; with the toolchain and the packages, which are copied into the box too, that is about 9 GiB, so the disk is 12 GiB instead of 5.

Not tried: a run of AMP itself, in real boxes. It costs nothing with the scripted agent, on a machine with full mode, from a checkout of agent-microbox-platform:

```sh
uv run --locked amp run --repository <path to agent-microbox> --agent scripted \
  --task 'echo >> docs/amp.md'
```

It ends with 0 when every check passed.
