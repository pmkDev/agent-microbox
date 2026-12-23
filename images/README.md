# Agent images

Layered, signed OCI images for boxes ([ADR-0008](../docs/adr/0008-signed-layered-images.md)).

| Image | Content |
|---|---|
| `ghcr.io/pmkdev/microbox-base` | Debian trixie slim (pinned by digest), `git`, `curl`, `ca-certificates`, user `agent` (uid 1000), `/workspace`, entrypoint |
| `ghcr.io/pmkdev/microbox-claude` | base + Node.js 24 (pinned) + Claude Code (exact version), auto-update off, permission prompts bypassed, own sandbox off |

The CLI image `ghcr.io/pmkdev/microbox-cli` (`images/cli/`) is not an agent image: it carries the `microbox` binary for consumers, see [CLI image](#cli-image).

## Box start contract

- The runtime CA exists only at run time, at `/.msb/tls/ca.pem` (TLS interception, [ADR-0010](../docs/adr/0010-allowed-names-only-tls-interception.md)).
- Images start as root. `microbox-entrypoint` adds the CA to the system trust store (`microbox-trust-ca`), then drops to `agent` with no capabilities and `no_new_privs`, and execs the command. If trusting the CA fails, the start fails.
- The CLI runs **every** command in the box through `/usr/local/bin/microbox-entrypoint`, also for exec-style calls that bypass the image entrypoint.
- `microbox-claude` points `NODE_EXTRA_CA_CERTS` at the system bundle, because Claude Code ships its own CA store.

## Checks

| Script | Proves |
|---|---|
| `check-no-login-state.sh <image>` | INV-24: no agent login or credential files (e.g. `~/.claude/.credentials.json`, `~/.codex/auth.json`) in the image; scans the exported filesystem from the host |
| `check-cli-image.sh <image> <sha256>` | The CLI image holds only `usr/local/bin/microbox`, executable, with the sha256 of the binary the release build produced |
| `check-ca-trust.sh <image>` | INV-15 (image side): with a test CA at `/.msb/tls/ca.pem`, curl, git (and node) trust it as `agent`; without it they reject the certificate; an unprivileged start with an untrusted CA is refused |

The `runtime-ca` job in `.github/workflows/images.yml` checks INV-15 against real microsandbox (KVM): allowed HTTPS succeeds, not-allowed HTTPS fails.

## Release

`.github/workflows/images.yml`:

- Pull requests: build and check only. No push, no signing, no OIDC token. A pull request into `main` that touches neither `images/`, the workflow nor [`.github/scripts/image-changes.sh`](../.github/scripts/image-changes.sh) builds nothing; every other pull request, and any doubt about the changed files, builds.
- The job `images` reports on every pull request, so it can be a required check: it passes when the images were built and passed their checks, or when none is affected. A failed, cancelled or unexpectedly skipped build fails it.
- `main` (changes under `images/`) and manual dispatch on `main`: build, check, push, SBOM (SPDX) and provenance attestations, keyless cosign signature. The job summary lists the digest references to pin in the CLI.

Signature identity the CLI verifies (INV-02):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main`
- issuer: `https://token.actions.githubusercontent.com`

The CLI boots only digests listed in [`image-digests.json`](image-digests.json) (compiled into the binary). After a publish on `main`, copy the JSON from the job summary into that file in a PR. Any other image needs `--dev-image` (refused in CI). Details: [docs/configuration.md](../docs/configuration.md#images).

## CLI image

`ghcr.io/pmkdev/microbox-cli` carries the `microbox` binary for consumers that embed the CLI in their own image (e.g. a Kubernetes Job image). It is `FROM scratch` with one file, `/usr/local/bin/microbox` (linux x86_64, dynamically linked against glibc and `libgcc_s`; built on `ubuntu-24.04`, so it needs glibc >= 2.39, e.g. Debian trixie or Ubuntu 24.04; the release notes state the exact minimum): no shell, no libc, no runtime, so it does not run on its own. It contains only the CLI: the image or host that runs it must provide KVM, the microsandbox runtime `msb` **0.8.4** (the CLI aborts on any other version, INV-03), `cosign` (agent image verification, INV-02) and `git`. The agent image digests in `image-digests.json` at the tagged commit are compiled into the binary.

`.github/workflows/release.yml`:

- Tag `vX.Y.Z` pushed on a commit of `main`, equal to the workspace version in `Cargo.toml`: the `build` job (read-only) compiles the binary on `ubuntu-24.04` and produces the SBOM (SPDX, from `Cargo.lock`); `publish` packages exactly those bytes (sha256 checked), checks the image, pushes `:vX.Y.Z` and `:sha-<commit>`, attaches provenance and SBOM attestations and signs keyless with cosign; `release` creates the GitHub release whose notes record the digest, the binary's sha256, the minimum glibc and the verification commands. Any other tag, or a commit not on `main`, fails before anything is published.
- Manual dispatch: dry run on any ref; builds and checks the binary and the image, publishes nothing.

Signature identity of the CLI image (one per release tag):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z`
- issuer: `https://token.actions.githubusercontent.com`

Verify and embed it pinned by digest (from the release notes):

```sh
cosign verify ghcr.io/pmkdev/microbox-cli@sha256:<digest> \
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
gh attestation verify oci://ghcr.io/pmkdev/microbox-cli@sha256:<digest> --repo pmkDev/agent-microbox \
  --signer-workflow pmkDev/agent-microbox/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z
```

```dockerfile
COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> /usr/local/bin/microbox /usr/local/bin/microbox
```

The L1 test `crates/microbox-cli/tests/release_artefact.rs` checks that every Dockerfile here builds only from digests, that the CLI image is `FROM scratch` plus the binary, that every workflow action is pinned by commit, that each write permission of the release workflow belongs to one job, and that this identity is documented.

## Updating versions

Change the pinned Debian or Node digest (`FROM` lines) or `CLAUDE_CODE_VERSION` in a PR; CI rebuilds and checks the images. The Claude Code build fails if the installed version differs from the pin.

## Local build

```sh
docker build -t microbox-base:dev images/base
docker build --build-arg BASE_IMAGE=microbox-base:dev -t microbox-claude:dev images/claude
images/check-no-login-state.sh microbox-claude:dev
images/check-ca-trust.sh microbox-claude:dev
```

Locally built images are unsigned; the CLI boots them only with `--dev-image`.
