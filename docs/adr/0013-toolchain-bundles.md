# ADR-0013: Toolchains are signed bundles, copied into the box

- Status: accepted with the merge of ticket #40. Copying signed bundles in, without a mount, is the owner's decision (spec [Repository runs](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/spec/repository-runs.md)).
- Date: 2026-12-23

## Context

An agent that works on a real repository needs its toolchain: an interpreter or compiler in the exact version the repository pins. The agent images hold none besides Node, and a repository often needs several at once. An image per combination does not scale: every new version multiplies the images to build, scan and sign.

A host mount per toolchain would start faster, but INV-30 allows none, and the owner decided against an exception (2026-12-23).

## Decision

- **One bundle is one toolchain in one exact version.** It is an OCI image `ghcr.io/pmkdev/microbox-toolchain-<name>` with exactly one gzip layer. The layer's root is the toolchain's directory; its programs are in `bin/`.
- **Trust works as for the agent images (INV-02).** `images.yml` builds, scans, signs and publishes a bundle on `main`. Its digest is pinned in `images/toolchain-digests.json`, which is compiled into the binary. The signature must carry the same identity.
- **A run names a toolchain, never its source (INV-11, INV-12).** The caller uses `--toolchain <name>@<version>`; a project policy uses `[toolchains.<name>]` with `version` and `reason`. There is no key for a registry, an image or a digest, and no development exception like `--dev-image`.
- **Everything is decided before a box starts.** A version that is not pinned ends the run at once and lists the available ones. Then `cosign verify` checks the signature and `cosign save` fetches the bundle. The host itself compares the manifest with the pinned digest and the layer with the digest in the manifest. The fetched files are not trusted before that, and the checked file is unlinked and kept open, so nothing can replace it afterwards.
- **It is a copy (INV-30).** The archive is streamed into the box through the same channel as the workspace (`SandboxRuntime::copy_in`), under the setup limit, and unpacked into `/opt/microbox/toolchains/<name>/<version>`. The directory is chosen by the host, so bundles never overlap and any of them combine.
- **The agent cannot change it.** Whatever the archive says, the result belongs to root, only root can write it, and nothing in it is set-id. A device or another special file fails the copy. `/etc/profile.d/microbox-toolchains.sh`, also root's, puts every `bin` first on `PATH`.
- **A bundle brings its own libraries** and needs only glibc from the image, so it does not depend on what an agent image happens to install. The Python bundle is the interpreter of the official `python` image. Its Debian libraries come with their package records, so the scanner and the SBOM see them. The Rust bundle also brings a C compiler, a linker and glibc's development files, because cargo cannot link without them and the agent images have none.
- **Exit code 11 `toolchain_rejected`** covers a missing version and a refused bundle.

## Consequences

- A new toolchain or version is one directory, one line in each of two job matrices and one pinned digest. The Rust code does not change ([images/README.md](../../images/README.md#toolchain-bundles)).
- A digest exists only after a publish on `main`, so a new bundle takes two tickets with a pull request each: one adds it, the other pins it and proves the published bundle in a box. Until the pin is merged, a run that asks for it is refused.
- `sha2` becomes a direct dependency of the library. It was already in the binary through the runtime's SDK.
- Every run downloads and copies its bundles again. The design allows a cache on the host, because every byte is checked on every use, but this ADR adds none; [ADR-0015](0015-image-store.md) adds the image store. The cost is documented in [limits](../limits.md).
- The image is scanned for login state before a bundle goes in, so INV-24 stays as it is. The bundle itself is checked for login state when it is built.
- The spec wants companies to add their own bundles through a reviewed path. That is not possible yet: the pins are compiled in and the signature identity is this repository's. It needs a ticket of its own. *Decided since, in [ADR-0016](0016-own-toolchains-by-own-build.md): with a build of their own.*
- `CopyIn` names what an archive holds. A folder of prepared packages (#42) becomes one more variant with its own directory and owner, not a second mechanism.

## Considered

- **Images per combination:** rejected, see Context.
- **A read-only host mount:** rejected, it needs an exception to INV-30.
- **An HTTP or OCI client in the library to fetch bundles:** rejected for now. cosign is already required and already talks to the registry.
- **A standalone Python build with static libraries:** simpler to unpack, but a scanner cannot see the OpenSSL inside it. For Python there was a better source; for Rust and Node see the amendment.

## Amendment: Rust and Node (#41, 2026-12-24)

- **The official builds of Rust and Node are used although they have libraries linked in that a scanner cannot see**, OpenSSL among them. That is the drawback for which a standalone Python was rejected above. The difference is the choice: the official Python image links Debian's libraries, while Rust and Node publish only builds like these. Building both here would add a large build to the trusted computing base, and the result would no longer be what projects test with. The gap is documented in [limits](../limits.md#security-limits).
- **npm in the Node bundle has an exception to the scan**, the first one. It is limited to one package, version, path and list of advisories, with its reason and the condition for removing it in [`.grype.yaml`](../../.grype.yaml).
- **The sample projects may use `unsafe`** where they prove that Rust links with C or loads into Python. They run only in a container or a box and are not part of any crate of this workspace, whose own code stays without it.

## Amendment: Chromium (#151, 2027-01-02)

- **Chromium is a toolchain like the others**, one bundle per build, for the Playwright version that drives it. The source is Playwright's official image, pinned by digest. Debian's `chromium-headless-shell` was considered: a scanner sees it, but it is not the build Playwright drives, and its version moves with Debian, so no Playwright version could be promised.
- **A bundle may say what else its programs need**, in `etc/microbox-env.sh`, which the profile for toolchains reads. The file comes from the signed, pinned bundle and belongs to root, so it adds no one who decides what runs in a box. The Chromium bundle needs it to point Playwright at the browser and the fontconfig library at its fonts.
- **The scan looks the version up itself**, because no scanner finds the browser in the image ([limits](../limits.md#security-limits)).
