# ADR-0016: Companies add their own toolchains with their own build

- Status: accepted (owner decision, Philipp, 2026-12-28, ticket #48)
- Date: 2026-12-28

## Context

The [spec for repository runs](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/spec/repository-runs.md) promises companies a reviewed, documented path to toolchains that this repository does not have, Java for example. A repository must still not be able to bring one. [ADR-0013](0013-toolchain-bundles.md) left the path open: the pins are compiled into the binary, and the one accepted signature identity is this repository's.

## Decision

- **A company builds its own microbox from a fork.** There it changes the signature identity to its own repository's, adds its bundles, publishes and pins them. The path is documented in [own-toolchains.md](../own-toolchains.md).
- **The CLI gets nothing new:** no option, no environment variable, no file on the host and no policy key names a bundle, a list of bundles or a signer. From the image store of [ADR-0015](0015-image-store.md), a run takes only what the build pins. INV-02 and INV-04 stay as they are. In a fork, "this repository" in them is the fork.
- **One identity for everything.** A company's build accepts only what the company signed, so its fork also builds the agent images and the bundles it keeps from here.

## Consequences

- What may enter a box is still decided by a reviewed change to one repository, and is still readable from the commit a binary was built from.
- The company maintains its fork: it merges each release from here, publishes the images again and pins them again.
- Whoever can change `main` in the fork, or its `images.yml`, decides what the company's boxes run. Protecting that branch is part of the path.
- It needs GitHub Actions and GHCR, because the signature identity is a GitHub workflow and the workflows push there.

## Considered

- **A reviewed list on the host, with bundles and their signer:** rejected for now. The company could use the published release and would build only its bundles. But whoever can write that file could bring any program into a box, so the file would need an owner, a protection and a check of its own, all inside the trusted computing base, and no company has asked for it yet. It can be added later without breaking the path above.
- **Several accepted identities in one binary:** rejected. It would save a fork from publishing the images again, at the price of every run having to know which signer may sign what.
