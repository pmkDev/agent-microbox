# ADR-0008: Layered, signed images, one agent per image

- Status: accepted
- Date: 2026-12-01

## Context

The box image is part of the trusted path. A tampered or unpinned image would undermine every other control.

## Decision

- `microbox-base` (Debian slim, git, runtime CA trust, non-root user) → one image per agent (`microbox-claude` first) → project images later.
- Agent versions are pinned and auto-update is disabled; updates arrive as dependency PRs and pass the test suite.
- Images are built in CI, signed keyless with cosign (GitHub OIDC), with SBOM and provenance attestations, and pushed to `ghcr.io/pmkdev/`.
- The CLI verifies digest and signature identity (this repository, the release workflow, `main`) before booting.

## Consequences

Adding an agent means one image plus one profile; the CLI does not change. *Changed since, in [ADR-0017](0017-agent-bundles.md): an agent can also come as an agent bundle, a recipe in the CLI, without an image of its own.*
