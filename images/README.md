# Agent images

Layered, signed OCI images for boxes ([ADR-0008](../docs/adr/0008-signed-layered-images.md)).

An agent can also come without an image of its own, as an agent bundle in `microbox-base` ([ADR-0017](../docs/adr/0017-agent-bundles.md)).

| Image | Content |
|---|---|
| `ghcr.io/pmkdev/microbox-base` | Debian trixie slim (pinned by digest), `git`, `curl`, `ca-certificates`, user `agent` (uid 1000), `/workspace`, entrypoint, process recorder |
| `ghcr.io/pmkdev/microbox-claude` | base + Node.js 26 (pinned) + Claude Code (exact version), auto-update off, permission prompts bypassed, own sandbox off |

The CLI image `ghcr.io/pmkdev/microbox-cli` (`images/cli/`) is not an agent image: it carries the `microbox` binary for consumers, see [CLI image](#cli-image).

## Box start contract

- The runtime CA exists only at run time, at `/.msb/tls/ca.pem` (TLS interception, [ADR-0010](../docs/adr/0010-allowed-names-only-tls-interception.md)).
- Images start as root. `microbox-entrypoint` adds the CA to the system trust store (`microbox-trust-ca`), then drops to `agent` with no capabilities and `no_new_privs`, and execs the command. If trusting the CA fails, the start fails.
- The CLI runs **every** command in the box through `/usr/local/bin/microbox-entrypoint`, also for exec-style calls that bypass the image entrypoint.
- `microbox-entrypoint --record-processes <port> <command>` runs the command under `microbox-recorder`, which reports every program start to the box's host service ([ADR-0014](../docs/adr/0014-process-recorder.md)). The CLI does this in every box with a host service. If recording cannot start, the command does not either (exit 125). The recorder is a static binary, executable by root only, built from `images/base/recorder` in a stage of `images/base/Dockerfile`. That directory is a Cargo workspace of its own with its own `Cargo.lock`, because the image build sees nothing outside `images/base`; a test keeps its dependencies at the versions of the repository's `Cargo.lock`.
- `microbox-claude` points `NODE_EXTRA_CA_CERTS` at the system bundle, because Claude Code ships its own CA store.

## Toolchain bundles

A toolchain bundle is one language's tools in one exact version, copied into a box next to the workspace ([ADR-0013](../docs/adr/0013-toolchain-bundles.md), [configuration](../docs/configuration.md#toolchains)). Each is a directory under `toolchains/`:

| Bundle | Image | Content |
|---|---|---|
| `toolchains/node-22` | `ghcr.io/pmkdev/microbox-toolchain-node` | Node 22.24.0 from the official `node` image, npm 11.21.3 (not the image's 10.9.9, because of its vulnerabilities) and TypeScript 6.0.3 (`tsc`, `tsserver`). agent-microbox-platform pins Node 22 and this TypeScript. A project's own TypeScript in `node_modules` wins, as always with npm scripts. No corepack, and no headers for native addons. |
| `toolchains/python-3.13` | `ghcr.io/pmkdev/microbox-toolchain-python` | Python 3.13.18 with pip and venv, from the official `python` image that agent-microbox-platform builds on, and the Debian libraries it needs. No Tk, no C compiler. |
| `toolchains/rust-1.97` | `ghcr.io/pmkdev/microbox-toolchain-rust` | Rust 1.97.0 (`rustc`, `cargo`, `rustfmt`, `clippy`, `rustdoc`), the version agent-microbox-platform pins, for the target `x86_64-unknown-linux-gnu`. Debian's gcc and binutils with glibc's development files come along, because cargo needs a linker and many crates compile C code. They are on `PATH` as `cc`, `gcc`, `ar` and so on. No C++, no link-time optimisation of C, no `make`, `cmake` or `pkg-config`. There is no `rustup`: a `rust-toolchain.toml` is ignored and `cargo +<version>` does not work. |
| `toolchains/rust-1.100` | the same | Rust 1.100.1, otherwise like `rust-1.97`. The debug information of its standard library is unpacked, because the scanner reads Rust's version there. |
| `toolchains/chromium-161` | `ghcr.io/pmkdev/microbox-toolchain-chromium` | Chrome's headless shell 161.0.8219.4 from Playwright's image, the build that Playwright 1.66.1 drives, laid out where Playwright looks for it, with the Ubuntu libraries it needs and the Liberation and Noto Color Emoji fonts. No headed Chromium, no Firefox or WebKit, no ffmpeg (no videos). No Node and no Playwright: a project brings those ([configuration](../docs/configuration.md#chromium)). |

What every bundle keeps to:

- `Dockerfile` with `ARG NAME=<name>` and `ARG VERSION=<exact version>`. The build fails if the tools report another version.
- The image is `FROM scratch` with **one** layer. Its root becomes `/opt/microbox/toolchains/<name>/<version>`; programs are in `bin/`.
- It needs nothing of the box's image but glibc, and works read-only and offline. (A program that Rust builds needs `libgcc_s.so.1` and a glibc as new as the bundle's, 2.41, where it runs; `microbox-base` has both.)
- A bundle whose programs need more than `PATH` says so in `etc/microbox-env.sh`, which the box's profile for toolchains reads.
- Libraries from Debian or Ubuntu packages come with the package's record in `var/lib/dpkg/status.d/<package>` and `etc/os-release`, so the scanner and the SBOM see them.
- Everything the build downloads is pinned: images by digest, files by the hash in `ADD --checksum`. `toolchains/debian.sh` holds what the bundles share: it brings the libraries along and fails when a program would still load one from outside.
- `smoke.sh` shows as the user `agent`, without a network, that the tools work.
- `project/` is a small project whose `test.sh` builds and tests it offline. `check.sh` runs it in a container, the L2 tests in a box.

`toolchains/build.sh` builds a bundle, `toolchains/check.sh` checks its shape and runs `smoke.sh` and the project in `microbox-base`, `toolchains/scan.sh` scans it with Grype. A HIGH or CRITICAL vulnerability with a fix fails the job; an exception goes into [`.grype.yaml`](../.grype.yaml) in the repository root with its reason. The scan does not see what is linked into a program ([limits](../docs/limits.md#security-limits)).

For a toolchain that this repository does not have, a company builds its own microbox: [Own toolchains](../docs/own-toolchains.md).

### Adding a bundle or a version

A digest exists only after a publish on `main`, so this takes two tickets, each with its own pull request:

1. **Ticket "add":** add the directory and its name to the matrix of `toolchains` and of `publish-toolchains` in `images.yml` (an L1 test compares them). A lockfile of its project goes into [`.amp.toml`](../.amp.toml). Review: the source is an official image pinned by digest or a download checked against a pinned hash; nothing is fetched at run time; the list of libraries is what the tools need; the scan is clean.
2. **After the merge** `images.yml` publishes and signs the bundle and writes its digest to the job summary. A new package on GHCR can start out private: then the maintainer makes it public once, or no host can fetch it.
3. **Ticket "pin", blocked by the first:** add the line from the job summary to [`toolchain-digests.json`](toolchain-digests.json). Review: the digest is the one of the job summary, and `cosign verify` accepts it with the identity [below](#release), and the L2 test of the published bundles runs it in a box: add it to `PUBLISHED` in `crates/microbox-microsandbox/tests/support/published.rs`, or an L1 test fails. The file has a single `commit`: the publish run whose digests were added last, so set it to yours. An older pin, such as Python's, can come from another run, so the job summary of the run at `commit` can show a different digest for it.

A new version of a toolchain with a pinned one keeps the old directory until no consumer names the old version. Removing a version from `toolchain-digests.json` ends its use with the next release.

## Checks

| Script | Proves |
|---|---|
| `check-no-login-state.sh <image>` | INV-24: no agent login or credential files (e.g. `~/.claude/.credentials.json`, `~/.codex/auth.json`) in the image; scans the exported filesystem from the host |
| `check-cli-image.sh <image> <sha256>` | The CLI image holds only `usr/local/bin/microbox` and the third-party licences; the binary is executable, with the sha256 of the binary the release build produced; the licences are not empty |
| `check-ca-trust.sh <image>` | INV-15 (image side): with a test CA at `/.msb/tls/ca.pem`, curl, git (and node) trust it as `agent`; without it they reject the certificate; an unprivileged start with an untrusted CA is refused. INV-60 (image side): the image holds the process recorder, for root only, and a command that cannot be recorded does not start. In an image with Claude Code: `agent` can read the managed settings and cannot change them |

The `runtime-ca` job in `.github/workflows/images.yml` checks INV-15 against real microsandbox (KVM): allowed HTTPS succeeds, not-allowed HTTPS fails.

## Release

`.github/workflows/images.yml`:

- Pull requests: build and check only. No push, no signing, no OIDC token. A pull request into `main` that touches neither `images/`, a root `.gitattributes` (it can change the scripts' line endings) or `.grype.yaml`, the workflow nor [`.github/scripts/image-changes.sh`](../.github/scripts/image-changes.sh) builds nothing; every other pull request, and any doubt about the changed files, builds.
- The job `images` reports on every pull request, so it can be a required check: it passes when the images and toolchain bundles were built and passed their checks, or when none is affected. A failed, cancelled or unexpectedly skipped build fails it.
- `main` (changes under `images/`, to `.gitattributes`, `.grype.yaml` or the workflow) and manual dispatch on `main`: build, check, push, SBOM (SPDX) and provenance attestations, keyless cosign signature. The job summary lists the digest references to pin in the CLI.

Signature identity the CLI verifies (INV-02):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main`
- issuer: `https://token.actions.githubusercontent.com`

The CLI boots only digests listed in [`image-digests.json`](image-digests.json) (compiled into the binary). After a publish on `main`, copy the JSON from the job summary into that file in a PR. Any other image needs `--dev-image` (refused in CI). Details: [docs/configuration.md](../docs/configuration.md#images).

## CLI image

`ghcr.io/pmkdev/microbox-cli` carries the `microbox` binary for consumers that embed the CLI in their own image (e.g. a Kubernetes Job image). It is `FROM scratch` with the program `/usr/local/bin/microbox` (linux x86_64, dynamically linked against glibc and `libgcc_s`; built on `ubuntu-24.04`, so it needs glibc >= 2.39, e.g. Debian trixie or Ubuntu 24.04; the release notes state the exact minimum): no shell, no libc, no runtime, so it does not run on its own. It contains only the CLI: the image or host that runs it must provide KVM, the microsandbox runtime `msb` **0.8.7** (the CLI aborts on any other version, INV-03), `cosign` (agent image verification, INV-02) and `git`. The agent image digests in `image-digests.json` at the tagged commit are compiled into the binary.

The only other file is `/usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt`: the crates the binary is built with, each with its licence and a link to its source, which MPL-2.0 asks for (`option-ext`). `cli/third-party-licences.sh` writes it from `Cargo.lock` with [cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cli/about.toml`, `cli/about.hbs`): in the release build, which also puts it on the GitHub release as a file, and in `deny.yml` on every pull request, to see that it still can. Whoever passes on the binary passes this file on too.

For a crate whose licence file cargo-about does not recognise, or that ships none, the list has the standard text of the licence, without the crate's copyright notice. So the script adds at the end every licence file of a crate with a notice that is not in the list (but none for a licence it offers as an alternative), and every file whose name says that it is on code of third parties. For a crate without a licence file whose text has a gap for the notice, it adds the copyright lines in the sources; `cookie-factory` and `sea-bae` have none. Not covered: Rust's own standard library, and code that a crate took from others and names only in a source file, not in a licence file (`futures-channel` and `tracing-subscriber` do so).

`.github/workflows/release.yml`:

- Tag `vX.Y.Z` pushed on a commit of `main`, equal to the workspace version in `Cargo.toml`: the `build` job (read-only) compiles the binary on `ubuntu-24.04`, checks `microbox --version`, produces the SBOM (SPDX, from `Cargo.lock`), the third-party licences and the SHA-256 of the binary, and writes a preview of the release notes. It also [installs](../docs/install.md) this program in a container, with a stand-in for its signature. `publish` takes exactly those bytes (sha256 checked), signs the binary with cosign and verifies that signature, also without network; writes `install.sh` (`.github/scripts/install-script.sh`) with the version, the SHA-256 of the program and of its signature, and Sigstore's keys filled in, and signs the script too, checked without network with the keys that are compiled into `microbox`; signs `install.ps1`; then it packages the image, checks it, pushes `:vX.Y.Z` and `:sha-<commit>`, compares the program in the registry's image with the file (`cmp`), attaches provenance and SBOM attestations, signs the image and writes the notes. `installation` (read-only) runs exactly these files through `install.sh` in a fresh Ubuntu 24.04, where the real cosign checks the real signature. `release` (`.github/scripts/release.sh`) creates the release as a draft, downloads the files it offers, checks that they are exactly the ones made here, and only then publishes it. Any other tag, a commit not on `main`, missing notes or a tag that already has a published release fail before anything is published.
- A failed job can run again. Each attempt of `release` makes a draft of its own and publishes only that one. A draft that a failed attempt left stays a draft; the log names it, and a person deletes it.
- Manual dispatch: dry run on any ref; builds and checks the binary, the image, the checksum, the installation and the notes, and publishes nothing. It does not sign: a keyless signature cannot be made without an entry in Sigstore's public transparency log.

The release holds:

| File | What |
|---|---|
| `install.ps1` | Prepares Windows 11 and installs the newest release in Ubuntu there ([docs/install.md](../docs/install.md#windows)). The same file as in the repository |
| `install.ps1.sigstore.json` | Its cosign signature bundle (keyless), for `cosign verify-blob` |
| `install.sh` | Installs exactly this version, with the runtime and `cosign` it needs ([docs/install.md](../docs/install.md)) |
| `install.sh.sigstore.json` | Its cosign signature bundle (keyless). `microbox update` runs `install.sh` only with it ([ADR-0020](../docs/adr/0020-an-update-is-the-signed-install-script.md)) |
| `microbox` | The program, byte for byte the one in the CLI image |
| `microbox.sha256` | Its SHA-256, for `sha256sum -c` |
| `microbox.sigstore.json` | Its cosign signature bundle (keyless), for `cosign verify-blob` |
| `THIRD-PARTY-LICENSES.txt` | The licences of the crates in the program |

The notes start with what is new, what breaks and how to update. A person writes these in `release-notes/vX.Y.Z.md`, in exactly the sections `## What is new`, `## What breaks` and `## How to update`, each with text (`Nothing.` if nothing breaks). The pull request that raises the version adds the file: a test fails without it. `.github/scripts/release-notes.sh` adds the installation, the download, the image and the agent images it pins.

Signature identity of the CLI image, of the program, of `install.sh` and of `install.ps1` (one per release tag):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z`
- issuer: `https://token.actions.githubusercontent.com`

Verify the downloaded program (cosign 3):

```sh
cosign verify-blob --bundle microbox.sigstore.json \
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  microbox
```

On a host without network, add `--trusted-root trusted_root.json`, with Sigstore's keys from a machine that has network: run `cosign initialize` there and copy `~/.sigstore/root/tuf-repo-cdn.sigstore.dev/targets/trusted_root.json`. The release notes have these commands with the tag filled in.

Verify the image and embed it pinned by digest (from the release notes):

```sh
cosign verify ghcr.io/pmkdev/microbox-cli@sha256:<digest> \
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify oci://ghcr.io/pmkdev/microbox-cli@sha256:<digest> --repo pmkDev/agent-microbox \
  --signer-workflow pmkDev/agent-microbox/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z
```

```dockerfile
COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> /usr/local/bin/microbox /usr/local/bin/microbox
COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt
```

The L1 test `crates/microbox-cli/tests/release_artefact.rs` checks that every Dockerfile here builds only from digests, that the CLI image is `FROM scratch` plus the binary and the third-party licences, that these may name every licence `deny.toml` allows, that every workflow action is pinned by commit, that each write permission of the release workflow belongs to one job, that a dry run publishes nothing, that the program, `install.sh` and `install.ps1` are signed and verified with exactly this identity, and that the program is compared with the image before it is released, and that this identity is documented. `install_script.rs` runs `install.sh` as a release has it, `install/test/windows.ps1` runs `install.ps1`, `release_notes.rs` the script of the release notes, and `release_publish.rs` the one that publishes the release, against a stand-in for `gh`.

## Updating versions

Renovate ([`renovate.json`](../renovate.json)) proposes updates as pull requests, once a release is 3 days old; a fix for a known vulnerability does not wait. Minor and patch updates merge by themselves once CI is green. The exceptions wait for a review: the agent bundle, the `cosign` of `install.sh`, crates, Rust images, the microsandbox runtime, major versions, new digests behind the same version and fixes for known vulnerabilities. CI rebuilds and checks the images. A pull request by hand works the same way.

Few pull requests are open at a time: a new one that waits for a review opens only while fewer than two are open, a new one that merges by itself while fewer than three are. Fixes for known vulnerabilities have no limit. The [dependency dashboard](https://github.com/pmkDev/agent-microbox/issues/69) lists the rest; a tick there opens one at once.

| Pin | What arrives | What a person does |
|---|---|---|
| Debian, Rust and Node images (`FROM` lines of `base/` and `claude/`) | Tag and digest | Review Rust and major versions. A new Rust for `base/` needs its toolchain bundle first ([why](../docs/amp.md#versions)), so it arrives only after a tick in the dependency dashboard. A new Debian release (after trixie) is never proposed. |
| `CLAUDE_CODE_VERSION` | The new version | Nothing for a minor or patch version. The build fails if the installed version differs from the pin. |
| The agent bundle in `crates/microbox/src/agent/claude_code.rs` | The new version, without checksum and size | [Raise them](#raising-an-agent-bundle), then review. The box tests fail until then. |
| Images of a toolchain bundle | Only a new digest behind the same version, and new versions of the second image of `rust-1.97`, which only supplies Debian packages | Review. A new toolchain version is a ticket: [Adding a bundle or a version](#adding-a-bundle-or-a-version). |
| Files checked with `ADD --checksum` (patchelf, npm, TypeScript, rustfmt, clippy) | Nothing | Raise version and hash by hand. |
| `cosign_version` in `install/install.sh` | The new version, without checksum | [Raise it](#raising-what-installsh-downloads), then review. The check `install` fails until then. |
| The systems of `install/test/Dockerfile` | A new digest behind the same version | Review. |
| Grype in `toolchains/scan.sh` | The new version | Update `grype_sha256`, or the scan fails. |
| cargo-deny in `.github/workflows/deny.yml`, cargo-about in `images/cli/third-party-licences.sh` | The new version | Nothing for a minor or patch version. |
| Crates | One pull request for all minor and patch versions: `Cargo.toml` and `Cargo.lock`, for a crate the process recorder also uses in both workspaces | Review. A test fails when the two lock files disagree and says how to repair it. cargo-deny fails for a licence or an advisory that `deny.toml` has no exception for. |
| microsandbox runtime | After a tick in the dependency dashboard, one pull request with the crates (`microsandbox`, `microsandbox-image`, `oci-client`, `reqwest`), `MSB_VERSION` in the workflows, `runtime_version` in `install/install.sh` and `PINNED_RUNTIME_VERSION` (INV-03) | Finish it: [the checksum in `install.sh`](#raising-what-installsh-downloads), `oci-client` and `reqwest` in the versions the new SDK uses, the version in the tests, the runtime-log fixtures, the docs (the setup in `README.md` installs it, with a `cosign` that is raised by hand too) and the review of [ADR-0011](../docs/adr/0011-runtime-channel-msb.md). |

After the merge of an image change, `images.yml` publishes new digests on `main`. `image-digests.json` and `toolchain-digests.json` are not Renovate's: a person copies the digests from the job summary in a second pull request ([Release](#release)).

### Raising an agent bundle

An [agent bundle](../docs/configuration.md#agent-bundles) is no image: the host downloads it from its maker, and only the checksum in its recipe says what may enter a box (INV-06). So version, checksum and size rise together, in one pull request. In the branch of Renovate's pull request, or in one of your own with the version as an argument:

```sh
images/claude-code-bundle.sh            # the version in the recipe
images/claude-code-bundle.sh <version>  # another one
```

The script downloads the archive, compares it with the integrity value of the npm registry and writes version, SHA-256 and size into the recipe. It refuses a version that is less than 3 days old. For a fix for a known vulnerability, `--vulnerability-fix` takes a younger one; the pull request names the advisories.

Review: the same command on the reviewer's machine changes nothing. The L2 test (`contract`, module `agent_bundle`) starts the new version in a box.

`CLAUDE_CODE_VERSION` of the image is a pin of its own. The two can differ.

### Raising what `install.sh` downloads

`install/install.sh` pins the microsandbox runtime and `cosign` by version and SHA-256. The checksum alone decides what a user gets, so both rise together, in one pull request. Raise the version in the script to a release that is at least 3 days old, or use the branch of Renovate's pull request, then:

```sh
install/checksums.sh update
```

It downloads the two files, compares each with the list of checksums that its maker publishes beside it, and writes SHA-256 and the name of the runtime's library into the script. It stops when the runtime's archive holds anything but `msb` and that library.

Review: `install/checksums.sh check` on the reviewer's machine agrees; the check `install` runs it too. `cosign` must stay at 3.1.6 or newer, because an [image store](../docs/configuration.md#image-store) needs it. The setup in the main `README.md` names the same two versions and the checksum of `cosign`: raise them there too. The L2 test (`binary_l2`) starts a box with both files.

## Local build

```sh
docker build -t microbox-base:dev images/base
docker build --build-arg BASE_IMAGE=microbox-base:dev -t microbox-claude:dev images/claude
images/check-no-login-state.sh microbox-claude:dev
images/check-ca-trust.sh microbox-claude:dev
images/toolchains/build.sh python-3.13 microbox-toolchain:dev      # prints python@3.13.18
images/toolchains/check.sh python-3.13 microbox-toolchain:dev python@3.13.18 microbox-base:dev
```

Locally built images are unsigned; the CLI boots them only with `--dev-image`. There is no such option for a toolchain bundle; the L2 tests use a locally built one through the library (`MICROBOX_L2_TOOLCHAINS`, see `.github/workflows/l2.yml`).
