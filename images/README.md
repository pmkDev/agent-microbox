# Agent images

Layered, signed OCI images for boxes ([ADR-0008](../docs/adr/0008-signed-layered-images.md)).

| Image | Content |
|---|---|
| `ghcr.io/pmkdev/microbox-base` | Debian trixie slim (pinned by digest), `git`, `curl`, `ca-certificates`, user `agent` (uid 1000), `/workspace`, entrypoint |
| `ghcr.io/pmkdev/microbox-claude` | base + Node.js 24 (pinned) + Claude Code (exact version), auto-update off, permission prompts bypassed, own sandbox off |

## Box start contract

- The runtime CA exists only at run time, at `/.msb/tls/ca.pem` (TLS interception, [ADR-0010](../docs/adr/0010-allowed-names-only-tls-interception.md)).
- Images start as root. `microbox-entrypoint` adds the CA to the system trust store (`microbox-trust-ca`), then drops to `agent` with no capabilities and `no_new_privs`, and execs the command. If trusting the CA fails, the start fails.
- The CLI runs **every** command in the box through `/usr/local/bin/microbox-entrypoint`, also for exec-style calls that bypass the image entrypoint.
- `microbox-claude` points `NODE_EXTRA_CA_CERTS` at the system bundle, because Claude Code ships its own CA store.

## Checks

| Script | Proves |
|---|---|
| `check-no-login-state.sh <image>` | INV-24: no agent login or credential files (e.g. `~/.claude/.credentials.json`, `~/.codex/auth.json`) in the image; scans the exported filesystem from the host |
| `check-ca-trust.sh <image>` | INV-15 (image side): with a test CA at `/.msb/tls/ca.pem`, curl, git (and node) trust it as `agent`; without it they reject the certificate; an unprivileged start with an untrusted CA is refused |

The `runtime-ca` job in `.github/workflows/images.yml` checks INV-15 against real microsandbox (KVM): allowed HTTPS succeeds, not-allowed HTTPS fails.

## Release

`.github/workflows/images.yml`:

- Pull requests: build and check only. No push, no signing, no OIDC token.
- `main` (changes under `images/`) and manual dispatch on `main`: build, check, push, SBOM (SPDX) and provenance attestations, keyless cosign signature. The job summary lists the digest references to pin in the CLI.

Signature identity the CLI verifies (INV-02):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main`
- issuer: `https://token.actions.githubusercontent.com`

The CLI boots only digests listed in [`image-digests.json`](image-digests.json) (compiled into the binary). After a publish on `main`, copy the JSON from the job summary into that file in a PR. It is empty until the first publish, so until then only `--dev-image` runs work (outside CI). Details: [docs/configuration.md](../docs/configuration.md#images).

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
